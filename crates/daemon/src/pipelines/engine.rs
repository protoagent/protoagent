//! Single-threaded pipeline state machine driver (`Engine`).

use super::transport::{on_node, Ended, Polled};
use super::workers::{
    CleanupJob, CleanupPool, CreateStepJob, DeleteJob, Done, StepJob, StepPool, WriteFeedbackJob,
    WritePortableHandoffJob,
};
use super::{read_run, Msg, NODE_AWAY, NODE_POLL};
use crate::manager::Manager;
use crate::registry::Status;
use crossbeam_channel::{unbounded, Receiver, Sender, TrySendError};
use protoagent_core::pipeline::cache::{CacheEntry, CacheKey, StepCache};
use protoagent_core::pipeline::{
    self, next, Action, Event, Reading, Run, RunState, StepKind, StepRun, StepState,
};
use protoagent_protocol::now_rfc3339;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Delay between writing text and sending `\r` to an interactive PTY session so TUIs like
/// Claude Code don't fold the trailing carriage return into a bracketed/rapid paste buffer.
const PTY_SUBMIT_DELAY: Duration = Duration::from_millis(200);

/// How often the cost and tokens of a run's sessions are read: while a step works, and while
/// the run waits for a human (a step's last turn ends after its handoff).
const METER_BUSY: Duration = Duration::from_secs(3);
const METER_QUIET: Duration = Duration::from_secs(30);
/// How long a run that is over is still metered: Claude reports its last turn and its session
/// cost only as it stops, and stopping takes up to 13 s.
const SETTLE: Duration = Duration::from_secs(30);

/// Identifies the blocking step action currently executing for a run, for deduplication.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FlightKind {
    CreateWorktree,
    CreateStep(usize),
    OpenStep(usize, String),
    WriteFeedback(usize, u32),
    WritePortableHandoff(usize, String),
}

impl FlightKind {
    fn of(act: &Action) -> Option<Self> {
        match act {
            Action::CreateWorktree => Some(Self::CreateWorktree),
            Action::CreateStep { step, .. } => Some(Self::CreateStep(*step)),
            Action::OpenStep { step, assignment } => {
                Some(Self::OpenStep(*step, assignment.clone()))
            }
            Action::WriteFeedback { step, attempt, .. } => {
                Some(Self::WriteFeedback(*step, *attempt))
            }
            Action::WritePortableHandoff { step, dest, .. } => {
                Some(Self::WritePortableHandoff(*step, dest.clone()))
            }
            _ => None,
        }
    }

    /// The event for this action having failed, aimed at the step it was for.
    fn failure(&self, reason: String) -> Event {
        match self {
            Self::CreateWorktree => Event::Blocked {
                assignment: String::new(),
                reason,
            },
            Self::CreateStep(step)
            | Self::WriteFeedback(step, _)
            | Self::WritePortableHandoff(step, _) => Event::ActionFailed {
                step: *step,
                reason,
            },
            Self::OpenStep(_, assignment) => Event::Blocked {
                assignment: assignment.clone(),
                reason,
            },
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

/// Per-step tracking for auto-handoff detection and one-reminder-per-turn throttling (`A2`).
struct IdleTrack {
    attempt: u32,
    /// handoff file `(mtime, len)` when this step attempt began (so stale files from attempt 0
    /// do not auto-close attempt 1)
    initial_stamp: Option<(std::time::SystemTime, u64)>,
    /// `turn_seq` for which we already reminded or delivered `pending_input`
    handled_turn: Option<u64>,
}

/// Polling of one step on another node.
#[derive(Default)]
struct NodePoll {
    /// a `PollNode` job is under way
    busy: bool,
    /// end of the last job
    at: Option<Instant>,
    /// since when `Polled::Lost` is all it gives
    away: Option<Instant>,
}

fn file_stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let md = std::fs::metadata(path).ok()?;
    Some((md.modified().ok()?, md.len()))
}

fn handoff_file_path(run: &Run, step: usize) -> PathBuf {
    Path::new(&pipeline::run_dir(run)).join(format!("handoff-{}.md", run.pipeline.steps[step].id))
}

fn is_agent_step(run: &Run, step: usize) -> bool {
    matches!(
        run.pipeline.steps[step].kind,
        StepKind::Role { .. } | StepKind::Agent { .. }
    )
}

fn uses_canonical_driver(m: &Manager, workdir: &str, agent: &str, headless: bool) -> bool {
    if !headless || agent == "sh" {
        return false;
    }
    let Ok(profile) = m.resolve_profile(workdir, agent) else {
        return false;
    };
    let kind = protoagent_core::agent::for_profile(&profile);
    match profile.acp.as_ref() {
        Some(c) => c.transport != protoagent_protocol::agent::HeadlessTransport::StreamJson,
        None => kind.config_client_name() == "acp",
    }
}

pub(super) struct Engine {
    m: Arc<Manager>,
    /// run.json path → state of every run that is not over
    active: HashMap<PathBuf, Run>,
    /// run.json path → currently executing blocking step action + queued follow-ups
    in_flight: HashMap<PathBuf, Flight>,
    /// run.json paths currently being deleted on a cleanup worker
    deleting: HashSet<PathBuf>,
    /// bounded overflow of `Stop` jobs when the cleanup pool queue is temporarily full
    pending_stops: VecDeque<String>,
    /// assignments with a `Stop` sent and not finished: one of them must not be opened again
    /// before it is down, or the stop would take the new session
    stopping: HashSet<String>,
    /// runs with a `Meter` job under way, and when each run was last metered
    metering: HashSet<PathBuf>,
    /// runs whose `Meter` job under way was overtaken by a reading of its own (`settle_replayed`,
    /// `StepJob::OpenStep`)
    outdated: HashSet<PathBuf>,
    metered_at: HashMap<PathBuf, Instant>,
    /// runs that are over, metered until the given time
    settling: HashMap<PathBuf, Instant>,
    /// delayed `\r` submits for non-headless PTY sessions
    pending_submits: Vec<(Instant, String)>,
    /// run.json path → in-memory auto-handoff / reminder tracking of its agent steps, by step
    idle_track: HashMap<PathBuf, HashMap<usize, IdleTrack>>,
    /// run.json path → keys of its `cacheable` steps as their sessions were opened, by step. Lost
    /// with the daemon: a step under way then ends without a cache entry
    cache_starts: HashMap<PathBuf, HashMap<usize, CacheKey>>,
    /// FIFO queue of local agent steps waiting for `max_concurrent_agents` capacity
    agent_wait_queue: VecDeque<(PathBuf, usize, String)>,
    /// stamp-cached node-level pipeline governor settings from `<home>/config.toml`
    node_config: (
        Option<(std::time::SystemTime, u64)>,
        pipeline::NodePipelineConfig,
    ),
    /// run.json path → step index → last `(assignment, session_instance_id, turn_outcome.seq)`
    /// already sent as `TurnError`
    handled_turn_errors: HashMap<PathBuf, HashMap<usize, (String, u64, u64)>>,
    next_gen: u64,
    runs_json: PathBuf,
    /// internal completion channel (unbounded: bounded by `active` + `deleting` workers)
    done_rx: Receiver<Done>,
    steps: StepPool,
    /// the same for steps on other nodes: a slow link must not hold up the steps of this machine
    node_steps: StepPool,
    cleanup: CleanupPool,
    /// the running steps on other nodes, by assignment
    node_polls: HashMap<String, NodePoll>,
}

impl Engine {
    pub(super) fn new(m: Arc<Manager>) -> Self {
        let runs_json = m.reg.home.join("runs.json");
        let (done_tx, done_rx) = unbounded();
        let steps = StepPool::new("engine-step", Arc::clone(&m), done_tx.clone());
        let node_steps = StepPool::new("engine-node", Arc::clone(&m), done_tx.clone());
        let cleanup = CleanupPool::new(Arc::clone(&m), done_tx);
        Self {
            m,
            active: HashMap::new(),
            in_flight: HashMap::new(),
            deleting: HashSet::new(),
            pending_stops: VecDeque::new(),
            stopping: HashSet::new(),
            metering: HashSet::new(),
            outdated: HashSet::new(),
            metered_at: HashMap::new(),
            settling: HashMap::new(),
            pending_submits: Vec::new(),
            idle_track: HashMap::new(),
            cache_starts: HashMap::new(),
            agent_wait_queue: VecDeque::new(),
            node_config: (None, pipeline::NodePipelineConfig::default()),
            handled_turn_errors: HashMap::new(),
            next_gen: 1,
            runs_json,
            done_rx,
            steps,
            node_steps,
            cleanup,
            node_polls: HashMap::new(),
        }
    }

    pub(super) fn run(mut self, rx: Receiver<Msg>) {
        self.recover();
        let mut last_tick = std::time::Instant::now();
        loop {
            // drain worker completions first so state transitions land before ticks/events
            while let Ok(done) = self.done_rx.try_recv() {
                self.on_done(done);
            }
            self.drain_pending_submits();
            let mut due = false;
            crossbeam_channel::select! {
                recv(self.done_rx) -> msg => match msg {
                    Ok(done) => self.on_done(done),
                    Err(_) => return,
                },
                recv(rx) -> msg => match msg {
                    Ok(Msg::Event(path, ev)) => {
                        self.before_event(&path, &ev);
                        self.feed(&path, ev);
                    }
                    Ok(Msg::Durable(path, ev, ack)) => {
                        self.before_event(&path, &ev);
                        self.feed_ack(&path, ev, Some(&ack));
                        // an event for a run that is over changes nothing: still answered
                        let _ = ack.try_send(Ok(()));
                    }
                    Ok(Msg::Handoff { path, verdict, ev, ack }) => {
                        self.on_handoff(&path, verdict, ev, &ack);
                    }
                    Ok(Msg::Replay(path, step, feedback, reply)) => {
                        let _ = reply.try_send(self.begin_replay(&path, step, feedback));
                    }
                    Ok(Msg::Delete(path, reply)) => self.begin_delete(path, reply),
                    Ok(Msg::Wake) => due = true,
                    Err(_) => return,
                },
                default(self.next_tick_timeout()) => due = true,
            }
            if due || last_tick.elapsed() >= self.next_tick_timeout() {
                self.tick();
                last_tick = std::time::Instant::now();
            }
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
                let wd = run.workdir.clone();
                // every running member of a `parallel` group
                let running: Vec<(usize, String)> =
                    pipeline::group_range(&run.pipeline.steps, run.cursor)
                        .filter_map(|i| match &run.steps[i].state {
                            StepState::Running { assignment, .. } => Some((i, assignment.clone())),
                            _ => None,
                        })
                        .collect();
                for (i, a) in running {
                    // a step on another node has no session here: its node brings it back
                    let info = self.m.reg.get(&a).map(|s| s.snapshot());
                    // `load_persisted` marks sessions that were running Stopped with EXIT_UNKNOWN
                    if info.is_ok_and(|i| {
                        i.status == Status::Stopped
                            && i.exit_code == protoagent_protocol::EXIT_UNKNOWN
                    }) {
                        if let Err(e) = self.m.assignment_open(&wd, &a) {
                            dwarn!("engine", "reopen {a}: {e:#}");
                        }
                    }
                    self.init_idle_track(&path, i);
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
        self.drain_pending_stops();
        self.drain_pending_submits();
        self.drain_agent_wait_queue();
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
            let g = protoagent_core::pipeline::group_range(&run.pipeline.steps, run.cursor);
            let running_members: Vec<(usize, String, bool)> = g
                .filter_map(|idx| match &run.steps[idx].state {
                    StepState::Running { assignment, .. } => Some((
                        idx,
                        assignment.clone(),
                        run.steps[idx].pending_input.is_some(),
                    )),
                    _ => None,
                })
                .collect();
            for (idx, assignment, had_pending_input) in running_members {
                if on_node(&assignment).is_some() {
                    self.poll_node(&path, assignment);
                    continue;
                }
                // a few fields, not a clone of the whole `SessionInfo`
                let (ev, alive, idle, waiting, turn_seq, instance_id, outcome) =
                    match self.m.reg.get(&assignment) {
                        Ok(s) => {
                            let (status, idle, waiting, exit_code, turn_seq) = s.step_state();
                            let alive = matches!(status, Status::Running | Status::Restarting);
                            let outcome = s.last_turn_outcome();
                            (
                                Event::Session {
                                    assignment: assignment.clone(),
                                    alive,
                                    idle,
                                    waiting,
                                    exit_code: Some(exit_code),
                                },
                                alive,
                                idle,
                                waiting,
                                turn_seq,
                                s.instance_id,
                                Some(outcome),
                            )
                        }
                        // the session was deleted under the run
                        Err(_) => (
                            Event::Session {
                                assignment: assignment.clone(),
                                alive: false,
                                idle: false,
                                waiting: false,
                                exit_code: None,
                            },
                            false,
                            false,
                            false,
                            0,
                            0,
                            None,
                        ),
                    };
                if let Some(outcome) = outcome {
                    if let Some(kind) = outcome.error_kind {
                        let seen = self
                            .handled_turn_errors
                            .get(&path)
                            .and_then(|m| m.get(&idx))
                            .is_some_and(|(a, inst, seq)| {
                                a == &assignment && *inst == instance_id && *seq == outcome.seq
                            });
                        if !seen {
                            self.handled_turn_errors
                                .entry(path.clone())
                                .or_default()
                                .insert(idx, (assignment.clone(), instance_id, outcome.seq));
                            let pre_err_stamp = self
                                .active
                                .get(&path)
                                .map(|r| file_stamp(&handoff_file_path(r, idx)))
                                .unwrap_or(None);
                            if self.idle_track_mut(&path, idx).is_none() {
                                self.init_idle_track(&path, idx);
                            }
                            if let Some(track) = self.idle_track_mut(&path, idx) {
                                track.handled_turn = Some(turn_seq);
                                track.initial_stamp = pre_err_stamp;
                            }
                            if kind != protoagent_protocol::events::TurnErrorKind::Cancelled {
                                let message = outcome
                                    .error
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(outcome.stop_reason);
                                self.feed(
                                    &path,
                                    Event::TurnError {
                                        assignment: assignment.clone(),
                                        kind,
                                        message,
                                        can_compact: outcome.can_compact,
                                        session_alive: alive,
                                    },
                                );
                                let still_same = self.active.get(&path).is_some_and(|r| {
                                    matches!(
                                        &r.steps[idx].state,
                                        StepState::Running { assignment: a, .. } if a == &assignment
                                    )
                                });
                                if !still_same {
                                    continue;
                                }
                                // Deliver any `pending_input` queued by `TurnError` (behind
                                // driver Compact/SetModel barriers) without falling through into
                                // `check_idle_handoff` on the same tick.
                                self.feed(&path, ev);
                                continue;
                            }
                        }
                    }
                }
                if !alive {
                    self.capture_tree(&path);
                    self.capture_unverified(&path, &assignment);
                }
                if had_pending_input && alive && idle && !waiting {
                    self.settle_replayed(&path, &assignment);
                }
                self.feed(&path, ev);
                self.check_idle_handoff(
                    &path,
                    &assignment,
                    alive,
                    idle,
                    waiting,
                    turn_seq,
                    had_pending_input,
                );
            }
            self.meter(&path);
        }
        self.meter_settling();
    }

    /// Asks a worker to look at a step on another node when it is due.
    fn poll_node(&mut self, path: &Path, assignment: String) {
        let Some(run) = self.active.get(path) else {
            return;
        };
        let Some(i) = (run.steps.iter()).position(|s| s.state.assignment() == Some(&assignment))
        else {
            return;
        };
        let poll = self.node_polls.entry(assignment.clone()).or_default();
        if poll.busy || poll.at.is_some_and(|t| t.elapsed() < NODE_POLL) {
            return;
        }
        let job = StepJob::PollNode {
            path: path.to_path_buf(),
            assignment,
            run_dir: PathBuf::from(pipeline::run_dir(run)),
            step_id: run.pipeline.steps[i].id.clone(),
        };
        // a full queue: the next tick asks again
        poll.busy = self.node_steps.send(job).is_ok();
    }

    fn on_node_polled(&mut self, path: &Path, assignment: String, polled: Polled) {
        let running = self.active.get(path).is_some_and(|r| {
            r.steps.iter().any(
                |s| matches!(&s.state, StepState::Running { assignment: a, .. } if *a == assignment),
            )
        });
        if !running {
            self.node_polls.remove(&assignment);
            // its result may have come in while the step was ended here: then nothing is left there
            self.dispatch_stop(assignment);
            return;
        }
        let spend = |reading| Event::Spend {
            assignment: assignment.clone(),
            reading,
        };
        match polled {
            Polled::Working { waiting, spent } => {
                self.node_polls.insert(
                    assignment.clone(),
                    NodePoll {
                        at: Some(Instant::now()),
                        ..Default::default()
                    },
                );
                self.feed(path, spend(spent));
                self.feed(
                    path,
                    Event::Session {
                        assignment,
                        alive: true,
                        idle: false,
                        waiting,
                        exit_code: None,
                    },
                );
            }
            Polled::Lost(reason) => {
                let poll = self.node_polls.entry(assignment.clone()).or_default();
                poll.busy = false;
                poll.at = Some(Instant::now());
                if poll.away.get_or_insert_with(Instant::now).elapsed() < NODE_AWAY {
                    return;
                }
                self.node_polls.remove(&assignment);
                self.feed(path, Event::Blocked { assignment, reason });
            }
            Polled::Broken(reason) => {
                self.node_polls.remove(&assignment);
                self.capture_tree(path);
                self.feed(
                    path,
                    Event::Blocked {
                        assignment: assignment.clone(),
                        reason,
                    },
                );
                self.dispatch_stop(assignment);
            }
            Polled::Ended { how, spent } => {
                self.node_polls.remove(&assignment);
                self.feed(path, spend(spent));
                self.close_node_step(path, &assignment, how);
                self.dispatch_stop(assignment);
            }
        }
    }

    /// Closes a step whose result has come from its node, as its session here would have.
    fn close_node_step(&mut self, path: &Path, assignment: &str, how: Ended) {
        self.capture_tree(path);
        self.capture_unverified(path, assignment);
        let a = || assignment.to_string();
        let rejected = how.verdict.as_ref().is_some_and(|v| !v.ok);
        if let Some(verdict) = how.verdict {
            self.feed(
                path,
                Event::Verdict {
                    assignment: a(),
                    verdict,
                },
            );
        }
        let is_run = self.active.get(path).is_some_and(|r| {
            (r.steps.iter().zip(&r.pipeline.steps)).any(|(s, p)| {
                s.state.assignment() == Some(assignment) && matches!(p.kind, StepKind::Run { .. })
            })
        });
        let ev = match how.failed {
            Some(reason) if !rejected => Event::Blocked {
                assignment: a(),
                reason,
            },
            None if is_run => Event::Session {
                assignment: a(),
                alive: false,
                idle: false,
                waiting: false,
                exit_code: Some(0),
            },
            _ => Event::Handoff { assignment: a() },
        };
        self.feed(path, ev);
    }

    /// Asks a step worker to read the run's meters when they are due.
    fn meter(&mut self, path: &Path) {
        // a step being opened reads its own meter (`StepJob::OpenStep`)
        if self.in_flight.contains_key(path) {
            return;
        }
        if let Some(run) = self.active.get(path) {
            let busy = run.steps.iter().any(|s| {
                matches!(
                    s.state,
                    StepState::Starting { .. } | StepState::Running { .. }
                )
            });
            let every = if busy { METER_BUSY } else { METER_QUIET };
            if self.meter_due(path, every) {
                let job = meter_job(path, run);
                self.send_meter(path, job);
            }
        }
    }

    fn meter_settling(&mut self) {
        let now = Instant::now();
        self.settling.retain(|_, until| *until > now);
        let paths: Vec<PathBuf> = self.settling.keys().cloned().collect();
        for path in paths {
            if self.meter_due(&path, METER_BUSY) {
                match read_run(&path) {
                    Some(run) => self.send_meter(&path, meter_job(&path, &run)),
                    None => {
                        self.settling.remove(&path);
                    }
                }
            }
        }
        let (active, settling) = (&self.active, &self.settling);
        self.metered_at
            .retain(|p, _| active.contains_key(p) || settling.contains_key(p));
    }

    fn meter_due(&self, path: &Path, every: Duration) -> bool {
        !self.metering.contains(path)
            && self
                .metered_at
                .get(path)
                .is_none_or(|t| t.elapsed() >= every)
    }

    fn send_meter(&mut self, path: &Path, job: Option<StepJob>) {
        self.metered_at.insert(path.to_path_buf(), Instant::now());
        // a full worker queue: the next round reads the same totals
        if job.is_some_and(|j| self.steps.send(j).is_ok()) {
            self.metering.insert(path.to_path_buf());
        }
    }

    fn on_metered(&mut self, path: &Path, readings: Vec<(String, Reading)>) {
        self.metering.remove(path);
        if self.outdated.remove(path) {
            return;
        }
        if self.active.contains_key(path) {
            for (assignment, reading) in readings {
                self.feed(
                    path,
                    Event::Spend {
                        assignment,
                        reading,
                    },
                );
            }
        } else if self.settling.contains_key(path) {
            // `next` changes nothing in a run that is over: only the meter still moves
            let Some(mut run) = read_run(path) else {
                return;
            };
            let mut changed = false;
            for (assignment, reading) in &readings {
                changed |= run.record_spend(assignment, reading);
            }
            if changed {
                write_run(&self.m.reg, path, &run);
            }
        }
    }

    /// Reads the meter of a replayed step's session that was still alive when the step opened (one
    /// that was down is read before it starts) right before its first message: the session is
    /// idle, so all it spent before the replay is reported by now and stays out of the new
    /// `max_usd` allowance. Runs once per replayed session, on this thread, so nothing is sent in
    /// between.
    fn settle_replayed(&mut self, path: &Path, assignment: &str) {
        let Some(run) = self.active.get(path) else {
            return;
        };
        // a paused run sends no message yet
        if run.state != RunState::Running || !run.replay_stale.iter().any(|a| a == assignment) {
            return;
        }
        let Some(i) = (run.steps.iter()).position(|s| s.state.assignment() == Some(assignment))
        else {
            return;
        };
        let headless = pipeline::headless(run, i);
        let reading = pipeline::read_spend(&self.m.reg.home, &run.workdir, assignment, headless);
        // a job under way may hold an older total, which would read as a new process
        if self.metering.contains(path) {
            self.outdated.insert(path.to_path_buf());
        }
        if let Some(reading) = reading {
            self.feed(
                path,
                Event::Spend {
                    assignment: assignment.to_string(),
                    reading,
                },
            );
        }
    }

    /// Starts a paused or finished run again from step `step`. The handoffs of the steps that run
    /// again are deleted first: a stale one would close its step at the first idle turn.
    fn begin_replay(&mut self, path: &Path, step: usize, feedback: String) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.deleting.contains(path) && !self.in_flight.contains_key(path),
            "the run is busy with a step, try again"
        );
        let mut run = match self.active.get(path) {
            Some(r) => r.clone(),
            None => read_run(path).ok_or_else(|| anyhow::anyhow!("run.json unreadable"))?,
        };
        let start = run.replay_start(step).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            run.worktree.is_empty() || Path::new(&run.worktree).is_dir(),
            "the run's worktree {} is gone",
            run.worktree
        );
        for i in start..run.steps.len() {
            let file = handoff_file_path(&run, i);
            if let Err(e) = std::fs::remove_file(&file) {
                anyhow::ensure!(
                    e.kind() == std::io::ErrorKind::NotFound,
                    "remove {}: {e}",
                    file.display()
                );
            }
        }
        // the tree may have changed since the run ended; `requires` compares with this one
        let dir = if run.worktree.is_empty() {
            &run.workdir
        } else {
            &run.worktree
        };
        if let Ok(hash) = pipeline::tree::fingerprint(Path::new(dir)) {
            run.tree = hash;
        }
        for (i, step) in run.steps.iter().enumerate().skip(start) {
            if let Some(assignment) = step_assignment(step) {
                if let Ok(s) = self.m.reg.get(&assignment) {
                    let outcome = s.last_turn_outcome();
                    if outcome.error_kind.is_some() {
                        self.handled_turn_errors
                            .entry(path.to_path_buf())
                            .or_default()
                            .insert(i, (assignment, s.instance_id, outcome.seq));
                    }
                }
            }
        }
        self.idle_track.remove(path);
        self.agent_wait_queue.retain(|(p, _, _)| p != path);
        self.settling.remove(path);
        self.active.insert(path.to_path_buf(), run);
        self.save_index();
        self.feed(
            path,
            Event::Replay {
                step,
                feedback,
                now: now_rfc3339(),
            },
        );
        Ok(())
    }

    fn init_idle_track(&mut self, path: &Path, step: usize) {
        let Some(run) = self.active.get(path) else {
            return;
        };
        if !is_agent_step(run, step) {
            return;
        }
        let attempt = run.steps[step].attempt;
        let initial_stamp = if attempt == 0 {
            None
        } else {
            file_stamp(&handoff_file_path(run, step))
        };
        self.idle_track
            .entry(path.to_path_buf())
            .or_default()
            .insert(
                step,
                IdleTrack {
                    attempt,
                    initial_stamp,
                    handled_turn: None,
                },
            );
    }

    fn idle_track_mut(&mut self, path: &Path, step: usize) -> Option<&mut IdleTrack> {
        self.idle_track.get_mut(path)?.get_mut(&step)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_idle_handoff(
        &mut self,
        path: &Path,
        assignment: &str,
        alive: bool,
        idle: bool,
        waiting: bool,
        turn_seq: u64,
        had_pending_input: bool,
    ) {
        if !(alive && idle && !waiting && turn_seq > 0) {
            return;
        }
        let (step, attempt, requires_verdict, handoff_path) = {
            let Some(run) = self.active.get(path) else {
                return;
            };
            if run.state != RunState::Running {
                return;
            }
            let running = pipeline::group_range(&run.pipeline.steps, run.cursor).find(|&i| {
                matches!(
                    &run.steps[i].state,
                    StepState::Running { assignment: a, .. } if a == assignment
                )
            });
            let Some(i) = running else {
                return;
            };
            if !is_agent_step(run, i)
                || run.steps[i].pending_input.is_some()
                || !run.steps[i].retry_after.is_empty()
            {
                return;
            }
            (
                i,
                run.steps[i].attempt,
                run.pipeline.steps[i].verdict,
                handoff_file_path(run, i),
            )
        };
        let needs_init = self
            .idle_track_mut(path, step)
            .is_none_or(|t| t.attempt != attempt);
        if needs_init {
            self.init_idle_track(path, step);
        }
        if had_pending_input {
            if let Some(track) = self.idle_track_mut(path, step) {
                track.handled_turn = Some(turn_seq);
                track.initial_stamp = file_stamp(&handoff_path);
            }
            return;
        }
        let cur_stamp = file_stamp(&handoff_path);
        let (is_fresh, already_handled) = match self.idle_track_mut(path, step) {
            Some(track) => (
                !requires_verdict && cur_stamp.is_some() && cur_stamp != track.initial_stamp,
                track.handled_turn == Some(turn_seq),
            ),
            None => return,
        };
        if is_fresh {
            self.capture_tree(path);
            self.capture_unverified(path, assignment);
            self.feed(
                path,
                Event::Handoff {
                    assignment: assignment.to_string(),
                },
            );
        } else if !already_handled {
            let reminder = if requires_verdict {
                "Reminder: submit a verdict with `protoagent handoff --verdict ok` or `protoagent handoff --verdict reject --finding \"<issue>\"` (or `--findings-file` inside run_dir).".to_string()
            } else {
                format!(
                    "Reminder: write your handoff summary to {} and run `protoagent handoff` (or `protoagent handoff --blocked \"<reason>\"`).",
                    handoff_path.display()
                )
            };
            if self.try_send_input(assignment, &reminder) {
                if let Some(track) = self.idle_track_mut(path, step) {
                    track.handled_turn = Some(turn_seq);
                }
            }
        }
    }

    /// Brings the run up to date with the disk before an event that may close a step.
    fn before_event(&mut self, path: &Path, ev: &Event) {
        if needs_tree_capture(ev) {
            self.capture_tree(path);
        }
        if let Event::Handoff { assignment } = ev {
            self.capture_unverified(path, assignment);
        }
    }

    fn on_handoff(
        &mut self,
        path: &Path,
        verdict: Option<pipeline::verdict::Verdict>,
        ev: Event,
        ack: &Sender<anyhow::Result<()>>,
    ) {
        let (Event::Handoff { assignment } | Event::Blocked { assignment, .. }) = &ev else {
            return;
        };
        let blocked = matches!(ev, Event::Blocked { .. });
        let done = !blocked && verdict.as_ref().is_none_or(|v| v.ok);
        if let Some(why) = self.late_handoff(path, assignment, done, blocked) {
            let _ = ack.try_send(Err(anyhow::anyhow!(why)));
            return;
        }
        if let Some(verdict) = verdict {
            let assignment = assignment.clone();
            self.feed(
                path,
                Event::Verdict {
                    assignment,
                    verdict,
                },
            );
        }
        self.before_event(path, &ev);
        self.feed_ack(path, ev, Some(ack));
        // a repeated handoff changes nothing: still answered
        let _ = ack.try_send(Ok(()));
    }

    /// Why a handoff would be dropped: the step of `assignment` is not running, and the agent must
    /// not take its handoff for recorded. None also for `done` on a step that is closed as done:
    /// an agent that missed the answer sends the same again. `blocked` counts as soon as the step
    /// is starting, as in `next`.
    fn late_handoff(
        &mut self,
        path: &Path,
        assignment: &str,
        done: bool,
        blocked: bool,
    ) -> Option<String> {
        let ended;
        let run = if self.load(path) {
            self.active.get(path)?
        } else {
            ended = read_run(path)?;
            &ended
        };
        let i = (run.steps.iter()).position(|s| {
            step_assignment(s).as_deref() == Some(assignment)
                || s.prev_assignment.as_deref() == Some(assignment)
        });
        let counts = i.is_some_and(|i| match run.steps[i].state {
            StepState::Running { .. } => !over(run),
            StepState::Starting { .. } => blocked && !over(run),
            StepState::Done { .. } => done && !run.steps[i].skipped,
            _ => false,
        });
        if counts {
            return None;
        }
        let id = |i: usize| run.pipeline.steps.get(i).map_or("?", |s| s.id.as_str());
        let now = if over(run) {
            "the run is over".to_string()
        } else {
            format!("the run is at step `{}`", id(run.cursor))
        };
        Some(format!(
            "this handoff was not recorded: step `{}` is not running, {now}. Its earlier result \
             stands; if the step starts again, you get a message",
            i.map_or("?", id)
        ))
    }

    /// Takes over the report of the step of `assignment`, which is about to close.
    fn capture_unverified(&mut self, path: &Path, assignment: &str) {
        if !self.load(path) {
            return;
        }
        let Some(run) = self.active.get(path) else {
            return;
        };
        let Some(i) = (run.steps.iter()).position(
            |s| matches!(&s.state, StepState::Running { assignment: a, .. } if a == assignment),
        ) else {
            return;
        };
        let dir = PathBuf::from(pipeline::run_dir(run));
        let items = super::report::read(&dir, &run.pipeline.steps[i].id);
        if items != run.steps[i].unverified {
            self.feed(
                path,
                Event::Unverified {
                    assignment: assignment.to_string(),
                    items,
                },
            );
        }
    }

    fn capture_tree(&mut self, path: &Path) {
        if !self.load(path) {
            return;
        }
        let Some(run) = self.active.get(path) else {
            return;
        };
        if over(run) {
            return;
        }
        let exec_dir = if run.worktree.is_empty() {
            PathBuf::from(&run.workdir)
        } else {
            PathBuf::from(&run.worktree)
        };
        let Ok(hash) = pipeline::tree::fingerprint(&exec_dir) else {
            return;
        };
        if !hash.is_empty() && hash != run.tree {
            self.feed(path, Event::Tree(hash));
        }
    }

    fn feed(&mut self, path: &Path, ev: Event) {
        self.feed_ack(path, ev, None);
    }

    /// `feed`; `ack` is answered right after the new state is written, before the actions run.
    fn feed_ack(&mut self, path: &Path, ev: Event, ack: Option<&Sender<anyhow::Result<()>>>) {
        if !self.load(path) {
            return;
        }
        let Some(run) = self.active.get(path) else {
            return;
        };
        let (new, acts) = next(run, &ev);
        let passed = newly_passed(run, &new);
        self.save(path, new);
        if let Some(ack) = ack {
            let _ = ack.try_send(Ok(()));
        }
        for step in passed {
            self.record_pass(path, step);
        }
        self.dispatch_actions(path, acts);
        if self.active.get(path).is_some_and(over) {
            self.active.remove(path);
            self.idle_track.remove(path);
            self.cache_starts.remove(path);
            self.handled_turn_errors.remove(path);
            self.agent_wait_queue.retain(|(p, _, _)| p != path);
            self.settling
                .insert(path.to_path_buf(), Instant::now() + SETTLE);
            self.save_index();
        }
        self.drain_agent_wait_queue();
    }

    /// The result of a `cacheable` step about to start, if this or an earlier run has it.
    fn cache_hit(&self, path: &Path, step: usize) -> Option<Event> {
        let run = self.active.get(path)?;
        if replayed_from(run, step) {
            return None;
        }
        let key = cache_key(run, step)?;
        let workdir = Path::new(&run.workdir);
        let mut cache = StepCache::load(workdir);
        let hit = cache.get(&key)?.clone();
        if run.pipeline.steps[step].verdict && !hit.verdict.as_ref().is_some_and(|v| v.ok) {
            return None;
        }
        // keeps the new order; without it the entry is only evicted earlier
        if let Err(e) = cache.save(workdir) {
            dwarn!("engine", "step cache: {e:#}");
        }
        Some(Event::CacheHit {
            step,
            from_run: hit.run_id,
            verdict: hit.verdict,
            unverified: hit.unverified,
        })
    }

    /// Remembers what a `cacheable` step starts from, see `record_pass`.
    fn note_cache_start(&mut self, path: &Path, step: usize) {
        let key = self.active.get(path).and_then(|r| cache_key(r, step));
        let starts = self.cache_starts.entry(path.to_path_buf()).or_default();
        match key {
            Some(k) => starts.insert(step, k),
            None => starts.remove(&step),
        };
    }

    /// Caches a step that passed, unless the tree or its script changed while it ran: the result
    /// then belongs to neither state, and a hit would lose the step's own changes.
    fn record_pass(&mut self, path: &Path, step: usize) {
        let start = (self.cache_starts.get_mut(path)).and_then(|s| s.remove(&step));
        let (Some(start), Some(run)) = (start, self.active.get(path)) else {
            return;
        };
        if cache_key(run, step).as_ref() != Some(&start) {
            return;
        }
        let workdir = Path::new(&run.workdir);
        let mut cache = StepCache::load(workdir);
        cache.insert(CacheEntry {
            key: start.as_str().to_string(),
            run_id: run.id.clone(),
            step_id: run.pipeline.steps[step].id.clone(),
            verdict: run.steps[step].verdict.clone(),
            unverified: run.steps[step].unverified.clone(),
            recorded_at: now_rfc3339(),
        });
        if let Err(e) = cache.save(workdir) {
            dwarn!("engine", "step cache: {e:#}");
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
            write_run(&self.m.reg, path, run);
        }
    }

    fn save_index(&self) {
        let mut paths: Vec<&PathBuf> = self.active.keys().collect();
        paths.sort();
        let res = serde_json::to_vec_pretty(&paths)
            .map_err(anyhow::Error::from)
            .and_then(|d| protoagent_core::paths::atomic_write_durable(&self.runs_json, &d));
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
        write_run(&self.m.reg, path, run);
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
                Action::Compact { assignment } => {
                    if let Err(e) = self
                        .m
                        .session_control(&assignment, protoagent_protocol::SessionControl::Compact)
                    {
                        dwarn!("engine", "compact {assignment}: {e:#}");
                        self.update(path, |r| {
                            if let Some(s) = r
                                .steps
                                .iter_mut()
                                .find(|s| s.state.assignment() == Some(assignment.as_str()))
                            {
                                s.overflow_recovered = false;
                            }
                        });
                        self.feed(
                            path,
                            Event::TurnError {
                                assignment,
                                kind: protoagent_protocol::events::TurnErrorKind::ContextOverflow,
                                message: format!("compact failed: {e:#}"),
                                can_compact: false,
                                session_alive: false,
                            },
                        );
                    }
                }
                Action::SetModel { assignment, model } => {
                    if let Err(e) = self.m.session_control(
                        &assignment,
                        protoagent_protocol::SessionControl::SetModel {
                            model: model.clone(),
                        },
                    ) {
                        dwarn!("engine", "set_model {assignment} ({model}): {e:#}");
                        self.update(path, |r| {
                            if let Some(s) = r
                                .steps
                                .iter_mut()
                                .find(|s| s.state.assignment() == Some(assignment.as_str()))
                            {
                                s.fallback_used = false;
                            }
                        });
                        self.feed(
                            path,
                            Event::TurnError {
                                assignment,
                                kind:
                                    protoagent_protocol::events::TurnErrorKind::ProviderOverloaded,
                                message: format!("set_model `{model}` failed: {e:#}"),
                                can_compact: false,
                                session_alive: false,
                            },
                        );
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
                        StartOutcome::Started => return,
                        StartOutcome::Failed => return self.continue_flight(path, rest),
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
        self.node_polls.remove(&assignment);
        if !self.stopping.insert(assignment.clone()) {
            return; // the stop under way takes it down
        }
        match self.cleanup.send(CleanupJob::Stop {
            assignment: assignment.clone(),
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // Keep stops bounded and retried on the engine thread instead of spawning
                // unbounded detached OS threads during bursts.
                if !self.pending_stops.iter().any(|a| a == &assignment) {
                    self.pending_stops.push_back(assignment);
                }
            }
            Err(TrySendError::Disconnected(_)) => {
                self.stopping.remove(&assignment);
                dwarn!("engine", "cleanup pool disconnected for stop {assignment}");
            }
        }
    }

    fn drain_pending_stops(&mut self) {
        while let Some(assignment) = self.pending_stops.pop_front() {
            match self.cleanup.send(CleanupJob::Stop {
                assignment: assignment.clone(),
            }) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    self.pending_stops.push_front(assignment);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
    }

    fn next_tick_timeout(&self) -> Duration {
        self.pending_submits
            .iter()
            .map(|(deadline, _)| *deadline)
            .min()
            .map(|earliest| {
                earliest
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(1))
            })
            .unwrap_or(Duration::from_secs(1))
    }

    fn drain_pending_submits(&mut self) {
        let now = Instant::now();
        let mut due = Vec::new();
        let mut i = 0;
        while i < self.pending_submits.len() {
            if now >= self.pending_submits[i].0 {
                due.push(self.pending_submits.swap_remove(i).1);
            } else {
                i += 1;
            }
        }
        for assignment in due {
            let _ = self.m.session_write(&assignment, b"\r");
        }
    }

    fn try_send_input(&mut self, assignment: &str, text: &str) -> bool {
        let target = self.m.reg.get(assignment).ok().filter(|s| {
            let i = s.snapshot();
            i.status == Status::Running && i.idle && i.waiting_since.is_empty()
        });
        match target {
            Some(s) if s.headless && s.driver_mailbox.is_some() => self
                .m
                .session_prompt(assignment, text.to_string(), Vec::new())
                .is_ok(),
            Some(s) if s.headless => {
                let line = s.kind.headless_user_message(text);
                self.m.session_write(assignment, line.as_bytes()).is_ok()
            }
            Some(_) if self.m.session_write(assignment, text.as_bytes()).is_ok() => {
                self.pending_submits
                    .push((Instant::now() + PTY_SUBMIT_DELAY, assignment.to_string()));
                true
            }
            Some(_) | None => false,
        }
    }

    fn exec_input(&mut self, path: &Path, assignment: String, text: String) {
        if !self.try_send_input(&assignment, &text) {
            // not idle any more: keep it for the next idle Session
            // on the step it is for: a `parallel` group has several at the cursor
            self.update(path, |r| {
                let step = (r.steps.iter_mut())
                    .find(|s| s.state.assignment() == Some(assignment.as_str()));
                if let Some(s) = step {
                    s.pending_input = Some(text);
                }
            });
        }
    }

    fn refresh_node_config(&mut self) -> &pipeline::NodePipelineConfig {
        let path = self.m.reg.home.join("config.toml");
        let stamp = file_stamp(&path);
        if stamp != self.node_config.0 {
            self.node_config = (stamp, pipeline::load_node_config(&self.m.reg.home));
        }
        &self.node_config.1
    }

    /// Counts local agent steps that currently hold a concurrency slot: `StepState::Running` or
    /// an in-flight `FlightKind::OpenStep`. `StepState::Done` is intentionally excluded because
    /// finished step sessions stay alive for `on_fail` loop-backs until the run finishes.
    fn active_local_agent_counts(&self) -> (usize, HashMap<PathBuf, usize>) {
        let mut total = 0usize;
        let mut per_run: HashMap<PathBuf, usize> = HashMap::new();
        for (path, run) in &self.active {
            let mut count = 0usize;
            for (i, s) in run.steps.iter().enumerate() {
                if is_agent_step(run, i) {
                    if let StepState::Running { assignment, .. } = &s.state {
                        if on_node(assignment).is_none() {
                            count += 1;
                        }
                    }
                }
            }
            if let Some(flight) = self.in_flight.get(path) {
                if let FlightKind::OpenStep(i, assignment) = &flight.kind {
                    if *i < run.steps.len()
                        && is_agent_step(run, *i)
                        && on_node(assignment).is_none()
                    {
                        count += 1;
                    }
                }
            }
            if count > 0 {
                total += count;
                per_run.insert(path.clone(), count);
            }
        }
        (total, per_run)
    }

    fn can_open_local_agent(&mut self, path: &Path, step: usize, assignment: &str) -> bool {
        let (is_local_agent, run_cap) = match self.active.get(path) {
            Some(r) if step < r.steps.len() => (
                is_agent_step(r, step) && on_node(assignment).is_none(),
                r.pipeline.max_concurrent_agents,
            ),
            _ => return true,
        };
        if !is_local_agent {
            return true;
        }
        let node_cap = self.refresh_node_config().max_concurrent_agents;
        if node_cap.is_none() && run_cap.is_none() {
            return true;
        }
        let (total, per_run) = self.active_local_agent_counts();
        node_cap.is_none_or(|cap| total < cap)
            && run_cap.is_none_or(|cap| per_run.get(path).copied().unwrap_or(0) < cap)
    }

    fn drain_agent_wait_queue(&mut self) {
        let n = self.agent_wait_queue.len();
        for _ in 0..n {
            let Some((path, step, assignment)) = self.agent_wait_queue.pop_front() else {
                break;
            };
            let still_waiting = self.active.get(&path).is_some_and(|r| {
                r.state == RunState::Running
                    && step < r.steps.len()
                    && matches!(
                        &r.steps[step].state,
                        StepState::Starting { assignment: a } if a == &assignment
                    )
            });
            if !still_waiting {
                continue;
            }
            if self.in_flight.contains_key(&path)
                || !self.can_open_local_agent(&path, step, &assignment)
            {
                self.agent_wait_queue.push_back((path, step, assignment));
                continue;
            }
            self.dispatch_actions(&path, vec![Action::OpenStep { step, assignment }]);
        }
    }

    fn clear_report(&self, path: &Path, step: usize) {
        if let Some(run) = self.active.get(path) {
            let dir = PathBuf::from(pipeline::run_dir(run));
            super::report::clear(&dir, &run.pipeline.steps[step].id);
        }
    }

    /// Starts one blocking step action on the step worker pool.
    fn start_step_action(
        &mut self,
        path: &Path,
        act: Action,
        queued: VecDeque<Action>,
    ) -> StartOutcome {
        match &act {
            Action::CreateStep { step, .. } => {
                // the step may have failed or been skipped while this waited in the queue
                let pending = self.active.get(path).is_some_and(|r| {
                    pipeline::group_range(&r.pipeline.steps, r.cursor).contains(step)
                        && r.steps[*step].state == StepState::Pending
                });
                if !pending {
                    return StartOutcome::Skipped;
                }
                if let Some(hit) = self.cache_hit(path, *step) {
                    self.feed(path, hit);
                    return StartOutcome::Skipped;
                }
                self.clear_report(path, *step);
            }
            Action::OpenStep { step, assignment } => {
                let starting = self.active.get(path).is_some_and(|r| {
                    matches!(&r.steps[*step].state, StepState::Starting { assignment: a } if a == assignment)
                });
                if !starting {
                    return StartOutcome::Skipped;
                }
                // reopened after a return: the tree may be the one it already passed on
                if let Some(hit) = self.cache_hit(path, *step) {
                    if let Some(starts) = self.cache_starts.get_mut(path) {
                        starts.remove(step);
                    }
                    self.feed(path, hit);
                    return StartOutcome::Skipped;
                }
                // `Done::Stopped` issues it again
                if self.stopping.contains(assignment) {
                    return StartOutcome::Skipped;
                }
                if !self.can_open_local_agent(path, *step, assignment) {
                    if !self
                        .agent_wait_queue
                        .iter()
                        .any(|(p, s, a)| p == path && s == step && a == assignment)
                    {
                        self.agent_wait_queue.push_back((
                            path.to_path_buf(),
                            *step,
                            assignment.clone(),
                        ));
                    }
                    return StartOutcome::Skipped;
                }
                self.agent_wait_queue
                    .retain(|(p, s, a)| !(p == path && s == step && a == assignment));
                self.clear_report(path, *step);
                self.note_cache_start(path, *step);
            }
            _ => {}
        }
        let Some(run) = self.active.get(path) else {
            return StartOutcome::Skipped;
        };
        let gen = self.next_gen;
        self.next_gen += 1;
        let (kind, job) = match act {
            Action::CreateWorktree => (
                FlightKind::CreateWorktree,
                StepJob::CreateWorktree {
                    path: path.to_path_buf(),
                    gen,
                    workdir: PathBuf::from(&run.workdir),
                    name: format!("{}-{}", run.pipeline.name, run.id),
                    id: run.id.clone(),
                },
            ),
            Action::CreateStep { step, mut spec } => {
                let dir = PathBuf::from(pipeline::run_dir(run));
                let mut synthesize_handoffs = Vec::new();
                let checks: Vec<(usize, Option<bool>)> = (0..step)
                    .filter(|&j| {
                        matches!(
                            run.steps[j].state,
                            StepState::Done {
                                assignment: Some(_),
                                ..
                            }
                        )
                    })
                    .map(|j| {
                        let p = dir.join(format!("handoff-{}.md", run.pipeline.steps[j].id));
                        let exists = p.exists();
                        if !exists && pipeline::headless(run, j) && is_agent_step(run, j) {
                            let prev_agent = run.steps[j].active_agent.as_deref().or_else(|| {
                                match &run.pipeline.steps[j].kind {
                                    StepKind::Agent { agent, .. } => Some(agent.as_str()),
                                    StepKind::Role { role } => run
                                        .roles
                                        .iter()
                                        .find(|r| r.id == *role || r.name == *role)
                                        .map(|r| r.agent.as_str()),
                                    _ => None,
                                }
                            });
                            if prev_agent.is_some_and(|a| {
                                uses_canonical_driver(&self.m, &run.workdir, a, true)
                            }) {
                                if let Some(from_a) = run.steps[j].state.assignment() {
                                    let max_bytes =
                                        run.pipeline.steps[step].handoff_max_bytes.unwrap_or(
                                            protoagent_core::handoff::DEFAULT_HANDOFF_MAX_BYTES,
                                        );
                                    synthesize_handoffs.push((j, from_a.to_string(), p, max_bytes));
                                    // Keep `None` until the worker synthesizes and re-renders prompt.
                                    return (j, None);
                                }
                            }
                        }
                        (j, Some(exists))
                    })
                    .collect();
                let changed = checks
                    .iter()
                    .any(|&(j, exists)| run.steps[j].has_handoff != exists);
                if changed {
                    self.update(path, |r| {
                        for (j, exists) in checks {
                            r.steps[j].has_handoff = exists;
                        }
                    });
                }
                let Some(run) = self.active.get(path) else {
                    return StartOutcome::Skipped;
                };
                if spec.agent != "sh" {
                    let caps = self
                        .m
                        .resolve_profile(&run.workdir, &spec.agent)
                        .map(|p| p.kind().caps())
                        .unwrap_or_else(|_| {
                            protoagent_core::agent::AgentKind::from_name(&spec.agent).caps()
                        });
                    if run.headless
                        && caps.headless
                        && (pipeline::headless(run, step)
                            || run.pipeline.steps[step].fallback_agent.as_deref()
                                == Some(spec.agent.as_str()))
                    {
                        spec.headless = true;
                    }
                    if caps.user_prompt || spec.headless {
                        spec.prompt = pipeline::render_prompt(run, step);
                    }
                }
                let prompt_run = (!synthesize_handoffs.is_empty()).then(|| run.clone());
                (
                    FlightKind::CreateStep(step),
                    StepJob::CreateStep(Box::new(CreateStepJob {
                        path: path.to_path_buf(),
                        gen,
                        step,
                        step_id: run.pipeline.steps[step].id.clone(),
                        pipeline_name: run.pipeline.name.clone(),
                        workdir: run.workdir.clone(),
                        run_id: run.id.clone(),
                        worktree: run.worktree.clone(),
                        branch: run.branch.clone(),
                        sandbox: if run
                            .pipeline
                            .holdout_needs_sandbox(&run.pipeline.steps[step])
                        {
                            Some(true)
                        } else {
                            run.pipeline.steps[step].sandbox
                        },
                        remote: (run.pipeline.steps[step].node.clone())
                            .map(|node| (node, pipeline::hand_over(run, step))),
                        synthesize_handoffs,
                        prompt_run,
                        active_agent: run.steps[step].active_agent.clone(),
                        active_model: run.steps[step].active_model.clone(),
                        exclude_assignments: run.steps[step].replaced_assignments.clone(),
                        spec,
                    })),
                )
            }
            Action::OpenStep { step, assignment } => {
                let stale =
                    (run.replay_stale.contains(&assignment)).then(|| pipeline::headless(run, step));
                if stale.is_some() && self.metering.contains(path) {
                    self.outdated.insert(path.to_path_buf());
                }
                (
                    FlightKind::OpenStep(step, assignment.clone()),
                    StepJob::OpenStep {
                        path: path.to_path_buf(),
                        gen,
                        step,
                        workdir: run.workdir.clone(),
                        assignment,
                        stale,
                    },
                )
            }
            Action::WriteFeedback {
                step,
                attempt,
                from,
                reason,
            } => {
                let from_assignment = run
                    .pipeline
                    .steps
                    .iter()
                    .position(|s| s.id == from)
                    // going back has already reset the failed step to `Pending`: its session is in
                    // `prev_assignment`
                    .and_then(|i| {
                        let s = &run.steps[i];
                        step_assignment(s).or_else(|| s.prev_assignment.clone())
                    });
                let file = Path::new(&pipeline::run_dir(run)).join(format!(
                    "feedback-{}-{attempt}.md",
                    run.pipeline.steps[step].id
                ));
                (
                    FlightKind::WriteFeedback(step, attempt),
                    StepJob::WriteFeedback(Box::new(WriteFeedbackJob {
                        path: path.to_path_buf(),
                        gen,
                        from_assignment,
                        file,
                        from,
                        reason,
                    })),
                )
            }
            Action::WritePortableHandoff {
                step,
                from_assignment,
                from_step_id,
                dest,
                max_bytes,
            } => {
                let run_dir = PathBuf::from(pipeline::run_dir(run));
                let exec_dir = if run.worktree.is_empty() {
                    PathBuf::from(&run.workdir)
                } else {
                    PathBuf::from(&run.worktree)
                };
                (
                    FlightKind::WritePortableHandoff(step, dest.clone()),
                    StepJob::WritePortableHandoff(Box::new(WritePortableHandoffJob {
                        path: path.to_path_buf(),
                        gen,
                        from_assignment,
                        from_step_id,
                        run_dir,
                        exec_dir,
                        dest: PathBuf::from(dest),
                        max_bytes,
                    })),
                )
            }
            _ => return StartOutcome::Skipped,
        };
        let pool = match &job {
            StepJob::CreateStep(j) if j.remote.is_some() => &mut self.node_steps,
            _ => &mut self.steps,
        };
        if let Err(e) = pool.send(job) {
            dwarn!("engine", "{}: step worker queue: {e}", path.display());
            self.feed(path, kind.failure(format!("pipeline worker busy: {e}")));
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
        self.drain_pending_stops();
        match done {
            Done::Metered { path, readings } => self.on_metered(&path, readings),
            Done::NodePolled {
                path,
                assignment,
                polled,
            } => self.on_node_polled(&path, assignment, polled),
            Done::Stopped(assignment) => {
                self.stopping.remove(&assignment);
                // a step that waited for this stop to open its session again
                let waiting: Vec<PathBuf> = (self.active.iter())
                    .filter(|(_, r)| {
                        r.steps.iter().any(|s| {
                            matches!(&s.state, StepState::Starting { assignment: a } if *a == assignment)
                        })
                    })
                    .map(|(p, _)| p.clone())
                    .collect();
                for path in waiting {
                    self.feed(&path, Event::Recover);
                }
            }
            Done::Deleted(path) => {
                self.deleting.remove(&path);
            }
            Done::FeedbackWritten { path, gen, result }
            | Done::PortableHandoffWritten { path, gen, result } => {
                let Some(mut flight) = self.take_flight(&path, gen) else {
                    return;
                };
                if let Some(reply) = flight.delete_after.take() {
                    self.dispatch_delete(path, reply, None, None);
                    return;
                }
                match result {
                    Ok(()) => self.continue_flight(&path, flight.queued),
                    Err(e) => self.fail_flight(&path, flight, &e),
                }
            }
            Done::Worktree { path, gen, result } => {
                let Some(mut flight) = self.take_flight(&path, gen) else {
                    return;
                };
                match result {
                    Ok((wt, br, base)) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, None, Some((wt, br)));
                            return;
                        }
                        self.update(&path, |r| {
                            r.worktree = wt;
                            r.branch = br;
                            if !base.is_empty() {
                                r.base = base;
                            }
                        });
                        self.capture_tree(&path);
                        self.continue_flight(&path, flight.queued);
                    }
                    Err(e) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, None, None);
                            return;
                        }
                        self.fail_flight(&path, flight, &e);
                    }
                }
            }
            Done::StepCreated {
                path,
                gen,
                step,
                synth_results,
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
                                for (prev_idx, ok) in synth_results {
                                    if let Some(s) = r.steps.get_mut(prev_idx) {
                                        s.has_handoff = Some(ok);
                                    }
                                }
                                r.steps[step].state = StepState::Starting {
                                    assignment: assignment.clone(),
                                }
                            });
                            flight
                                .queued
                                .push_front(Action::OpenStep { step, assignment });
                            self.continue_flight(&path, flight.queued);
                        } else if on_node(&assignment).is_some() {
                            // the run is over, and the node has started it already
                            self.dispatch_stop(assignment);
                        }
                    }
                    Err(e) => {
                        if let Some(reply) = flight.delete_after.take() {
                            self.dispatch_delete(path, reply, None, None);
                            return;
                        }
                        self.fail_flight(&path, flight, &e);
                    }
                }
            }
            Done::StepOpened {
                path,
                gen,
                step,
                assignment,
                settled,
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
                        if let Some(reading) = settled {
                            let a = assignment.clone();
                            self.feed(
                                &path,
                                Event::Spend {
                                    assignment: a.clone(),
                                    reading,
                                },
                            );
                            self.update(&path, |r| r.replay_stale.retain(|x| *x != a));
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
                            self.init_idle_track(&path, step);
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
                        self.fail_flight(&path, flight, &e);
                    }
                }
            }
        }
        self.drain_agent_wait_queue();
    }

    fn take_flight(&mut self, path: &Path, gen: u64) -> Option<Flight> {
        if self.in_flight.get(path).is_some_and(|f| f.gen == gen) {
            self.in_flight.remove(path)
        } else {
            None
        }
    }

    /// The action of `flight` failed: its step fails, and what waited behind it goes on, since that
    /// may be another member of a `parallel` group.
    fn fail_flight(&mut self, path: &Path, flight: Flight, e: &anyhow::Error) {
        dwarn!("engine", "{}: {e:#}", path.display());
        self.feed(path, flight.kind.failure(format!("{e:#}")));
        self.continue_flight(path, flight.queued);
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
            Some(r) => {
                self.idle_track.remove(&path);
                self.cache_starts.remove(&path);
                self.handled_turn_errors.remove(&path);
                self.agent_wait_queue.retain(|(p, _, _)| p != &path);
                r
            }
            None => match read_run(&path) {
                Some(r) => r,
                None => {
                    let _ = reply.send(Err(anyhow::anyhow!("run.json unreadable")));
                    return;
                }
            },
        };
        self.settling.remove(&path);
        self.save_index();
        self.drain_agent_wait_queue();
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

fn write_run(reg: &crate::registry::Registry, path: &Path, run: &Run) {
    let res = serde_json::to_vec_pretty(run)
        .map_err(anyhow::Error::from)
        .and_then(|d| protoagent_core::paths::atomic_write_durable(path, &d));
    match res {
        Ok(()) => reg.projects_changed(),
        Err(e) => dwarn!("engine", "write {}: {e:#}", path.display()),
    }
}

/// The job that reads the meters of the run's agent sessions; None when it has none yet.
fn meter_job(path: &Path, run: &Run) -> Option<StepJob> {
    let mut sessions: Vec<(String, bool)> = Vec::new();
    for (i, s) in run.steps.iter().enumerate() {
        if !is_agent_step(run, i) {
            continue;
        }
        for a in [step_assignment(s), s.prev_assignment.clone()]
            .into_iter()
            .flatten()
        {
            // a node tells the spend of its step itself
            if on_node(&a).is_none() && !sessions.iter().any(|(x, _)| *x == a) {
                sessions.push((a, pipeline::headless(run, i)));
            }
        }
    }
    (!sessions.is_empty()).then(|| StepJob::Meter {
        path: path.to_path_buf(),
        workdir: run.workdir.clone(),
        sessions,
    })
}

/// The cache key of a `cacheable` step on the run's current tree. None for a step the run went
/// back to: it has feedback to work on, which the key does not cover.
fn cache_key(run: &Run, step: usize) -> Option<CacheKey> {
    if !run.pipeline.steps[step].cacheable || run.steps[step].attempt > 0 {
        return None;
    }
    let exec_dir = if run.worktree.is_empty() {
        &run.workdir
    } else {
        &run.worktree
    };
    let snap = pipeline::trust::snapshot_in(
        Path::new(&run.workdir),
        Path::new(exec_dir),
        &run.pipeline.name,
    )
    .ok()?;
    CacheKey::new(run, step, &snap)
}

/// The user asked for this step itself (a replay from it, or Retry), so it has to run again.
fn replayed_from(run: &Run, step: usize) -> bool {
    let id = &run.pipeline.steps[step].id;
    (run.history.iter().rev())
        .find(|h| h.step == *id && h.event != "started")
        .is_some_and(|h| h.event == "replayed" || h.event == "retry")
}

/// `cacheable` steps whose session closed them successfully in the transition `old` → `new`.
fn newly_passed(old: &Run, new: &Run) -> Vec<usize> {
    (0..new.steps.len())
        .filter(|&i| {
            let s = &new.steps[i];
            new.pipeline.steps[i].cacheable
                && !s.skipped
                && matches!(
                    s.state,
                    StepState::Done {
                        assignment: Some(_),
                        ..
                    }
                )
                && !matches!(old.steps[i].state, StepState::Done { .. })
                && (!new.pipeline.steps[i].verdict || s.verdict.as_ref().is_some_and(|v| v.ok))
        })
        .collect()
}

fn needs_tree_capture(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Handoff { .. }
            | Event::Approve
            | Event::Skip
            | Event::Resume
            | Event::Retry
            | Event::Recover
    )
}

pub(crate) fn over(r: &Run) -> bool {
    matches!(
        r.state,
        RunState::Done | RunState::Failed | RunState::Aborted
    )
}

/// The assignment a step has or last had.
pub(super) fn step_assignment(s: &StepRun) -> Option<String> {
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

    /// Which handoffs count in each state of their step.
    #[test]
    fn a_handoff_counts_only_where_next_records_it() {
        let home = std::env::temp_dir().join(format!("pa-engine-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let mut e = Engine::new(Arc::new(Manager::new(
            home.clone(),
            std::process::id() as i32,
        )));
        let path = home.join("run.json");
        let mut run: Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .unwrap();
        let i = run.cursor;
        let a = || "late-a".to_string();
        let states = [
            // state, (done, reject, blocked) count
            (
                StepState::Starting { assignment: a() },
                (false, false, true),
            ),
            (
                StepState::Running {
                    assignment: a(),
                    since: String::new(),
                },
                (true, true, true),
            ),
            (
                StepState::Done {
                    assignment: Some(a()),
                    ended_at: String::new(),
                },
                (true, false, false),
            ),
            (StepState::Pending, (false, false, false)),
        ];
        for (state, want) in states {
            run.steps[i].state = state.clone();
            run.steps[i].prev_assignment = Some(a());
            e.active.insert(path.clone(), run.clone());
            let mut counts =
                |done, blocked| e.late_handoff(&path, "late-a", done, blocked).is_none();
            let got = (
                counts(true, false),
                counts(false, false),
                counts(false, true),
            );
            assert_eq!(got, want, "{state:?}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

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

    /// A replay gives every member of a `parallel` group its own message: one that cannot be sent
    /// waits on its own step.
    #[test]
    fn an_unsent_input_goes_back_to_its_own_parallel_step() {
        let home = std::env::temp_dir().join(format!("pa-exec-input-par-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let mut e = Engine::new(Arc::new(Manager::new(
            home.clone(),
            std::process::id() as i32,
        )));
        let json = r#"{
          "v": 1, "id": "r1",
          "pipeline": {"name": "audit", "step": [
            {"id": "a", "agent": "claude", "parallel": "g"},
            {"id": "b", "agent": "codex", "parallel": "g"}]},
          "roles": [], "workdir": "/p", "state": "running", "cursor": 0,
          "steps": [
            {"attempt": 0, "state": "running", "assignment": "s-a", "since": ""},
            {"attempt": 0, "state": "running", "assignment": "s-b", "since": ""}],
          "history": [], "created_at": "2026-11-05T10:00:00Z"
        }"#;
        let path = home.join("run.json");
        e.save(&path, serde_json::from_str(json).unwrap());
        // neither session exists, so neither message can be sent
        e.exec_input(&path, "s-a".into(), "do a".into());
        e.exec_input(&path, "s-b".into(), "do b".into());
        let steps = &e.active[&path].steps;
        assert_eq!(steps[0].pending_input.as_deref(), Some("do a"));
        assert_eq!(steps[1].pending_input.as_deref(), Some("do b"));
        // a step that moved on has no use for it
        e.exec_input(&path, "gone".into(), "late".into());
        assert_eq!(
            e.active[&path].steps[0].pending_input.as_deref(),
            Some("do a")
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Whatever action of a `parallel` member fails, that member fails and the others still start;
    /// without the worktree none can.
    #[test]
    fn a_failed_action_fails_its_step_and_the_other_members_go_on() {
        let home = std::env::temp_dir().join(format!("pa-engine-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let m = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
        let mut e = Engine::new(Arc::clone(&m));
        let json = r#"{
          "v": 1, "id": "r1",
          "pipeline": {"name": "audit", "step": [
            {"id": "code", "agent": "claude"},
            {"id": "a", "agent": "claude", "parallel": "g", "join": "all_ok"},
            {"id": "b", "agent": "codex", "parallel": "g", "join": "all_ok", "node": "mac"}]},
          "roles": [], "workdir": "/p", "state": "running", "cursor": 1,
          "steps": [
            {"attempt": 0, "state": "done", "assignment": "s-code", "ended_at": ""},
            {"attempt": 0, "state": "pending"},
            {"attempt": 0, "state": "pending"}],
          "history": [], "created_at": "2026-11-05T10:00:00Z"
        }"#;
        let run: Run = serde_json::from_str(json).unwrap();
        let path = home.join("run.json");
        let create = |step| Action::CreateStep {
            step,
            spec: Default::default(),
        };
        let failed = |s: &StepRun| matches!(s.state, StepState::Failed { .. });
        let oops = || anyhow::anyhow!("oops");
        let flight = |kind, queued: Vec<Action>| Flight {
            gen: 1,
            kind,
            queued: queued.into(),
            delete_after: None,
        };
        let starting = |a: &str| StepState::Starting {
            assignment: a.into(),
        };

        // a full worker queue; `b` goes through the pool of the nodes
        e.steps = StepPool::refusing(Arc::clone(&m), unbounded().0);
        e.save(&path, run.clone());
        e.dispatch_actions(&path, vec![create(1), create(2)]);
        assert!(failed(&e.active[&path].steps[1]));
        assert_eq!(e.active[&path].steps[2].state, StepState::Pending);
        assert_eq!(e.in_flight[&path].kind, FlightKind::CreateStep(2));

        // the session of `a` does not open
        let mut opening = run.clone();
        opening.steps[1].state = starting("s-a");
        e.save(&path, opening);
        let kind = FlightKind::OpenStep(1, "s-a".into());
        e.in_flight
            .insert(path.clone(), flight(kind, vec![create(2)]));
        e.on_done(Done::StepOpened {
            path: path.clone(),
            gen: 1,
            step: 1,
            assignment: "s-a".into(),
            settled: None,
            result: Err(oops()),
        });
        assert!(failed(&e.active[&path].steps[1]));
        assert_eq!(e.in_flight[&path].kind, FlightKind::CreateStep(2));

        // the worktree is not made
        e.save(&path, run.clone());
        e.in_flight.insert(
            path.clone(),
            flight(FlightKind::CreateWorktree, vec![create(1), create(2)]),
        );
        e.on_done(Done::Worktree {
            path: path.clone(),
            gen: 1,
            result: Err(oops()),
        });
        let r = &e.active[&path];
        assert!(failed(&r.steps[1]) && failed(&r.steps[2]), "{r:?}");
        assert_eq!(r.state, RunState::Paused);
        assert!(!e.in_flight.contains_key(&path));

        // a return whose feedback is not written: its step is `Starting`, about to be reopened
        let mut back = run;
        back.cursor = 0;
        back.steps[0].state = starting("s-code");
        e.save(&path, back);
        let open = Action::OpenStep {
            step: 0,
            assignment: "s-code".into(),
        };
        e.in_flight.insert(
            path.clone(),
            flight(FlightKind::WriteFeedback(0, 1), vec![open]),
        );
        e.on_done(Done::FeedbackWritten {
            path: path.clone(),
            gen: 1,
            result: Err(oops()),
        });
        let r = &e.active[&path];
        assert!(
            matches!(&r.steps[0].state, StepState::Failed { reason, .. } if reason == "oops"),
            "{r:?}"
        );
        assert_eq!(r.state, RunState::Paused);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn exec_input_sends_ndjson_without_cr_for_headless_session() {
        let home = std::env::temp_dir().join(format!("pa-exec-input-hl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let out_file = home.join("stdin.out");
        let mut env = std::collections::BTreeMap::new();
        env.insert("OUT".into(), out_file.to_string_lossy().into_owned());
        let child = crate::pty::PtyChild::spawn_pipes(
            r#"sh -c 'head -n 1 > "$OUT"'"#,
            home.to_str().unwrap(),
            &env,
            |_| {},
        )
        .unwrap();
        let m = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
        let info = protoagent_protocol::SessionInfo {
            name: "hl-step".into(),
            workdir: home.to_str().unwrap().into(),
            profile: Some("claude".into()),
            status: Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let s = Arc::new(crate::registry::Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Claude,
            ..crate::registry::Session::new(
                "hl-step",
                "claude",
                "sh",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        assert!(s.on_turn(crate::turn::Event::TurnEnd(String::new())));
        m.reg
            .sessions
            .write()
            .unwrap()
            .insert("hl-step".into(), Arc::clone(&s));

        let mut e = Engine::new(m);
        let run_path = home.join("run.json");
        e.exec_input(&run_path, "hl-step".into(), "fix the test".into());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let bytes = loop {
            if let Ok(b) = std::fs::read(&out_file) {
                if !b.is_empty() {
                    break b;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "headless child did not receive input"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(!bytes.contains(&b'\r'), "unexpected CR in {bytes:?}");
        assert!(bytes.ends_with(b"\n"), "missing trailing LF in {bytes:?}");
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["type"], "user");
        assert_eq!(v["message"]["content"], "fix the test");

        child.close_input();
        child.kill();
        let _ = nix::sys::wait::waitpid(nix::unistd::Pid::from_raw(child.pid), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn exec_input_defers_cr_for_pty_session() {
        let home = std::env::temp_dir().join(format!("pa-exec-input-pty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let out_file = home.join("stdin.out");
        let mut env = std::collections::BTreeMap::new();
        env.insert("OUT".into(), out_file.to_string_lossy().into_owned());
        let child = crate::pty::PtyChild::spawn_pipes(
            r#"sh -c 'cat > "$OUT"'"#,
            home.to_str().unwrap(),
            &env,
            |_| {},
        )
        .unwrap();
        let m = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
        let info = protoagent_protocol::SessionInfo {
            name: "pty-step".into(),
            workdir: home.to_str().unwrap().into(),
            profile: Some("claude".into()),
            status: Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let s = Arc::new(crate::registry::Session {
            headless: false,
            kind: protoagent_core::agent::AgentKind::Claude,
            ..crate::registry::Session::new(
                "pty-step",
                "claude",
                "sh",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        assert!(s.on_turn(crate::turn::Event::TurnEnd(String::new())));
        m.reg
            .sessions
            .write()
            .unwrap()
            .insert("pty-step".into(), Arc::clone(&s));

        let mut e = Engine::new(m);
        let run_path = home.join("run.json");
        e.exec_input(&run_path, "pty-step".into(), "fix the test".into());

        assert_eq!(e.pending_submits.len(), 1);
        assert!(e.next_tick_timeout() <= PTY_SUBMIT_DELAY);

        // Before the deadline, drain_pending_submits must not send `\r`.
        e.drain_pending_submits();
        assert_eq!(e.pending_submits.len(), 1);

        // After the deadline, drain_pending_submits sends `\r`.
        std::thread::sleep(PTY_SUBMIT_DELAY + std::time::Duration::from_millis(20));
        e.drain_pending_submits();
        assert!(e.pending_submits.is_empty());

        child.close_input();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let bytes = loop {
            if let Ok(b) = std::fs::read(&out_file) {
                if b == b"fix the test\r" {
                    break b;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pty child did not receive text followed by CR"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(bytes, b"fix the test\r");

        child.kill();
        let _ = nix::sys::wait::waitpid(nix::unistd::Pid::from_raw(child.pid), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn write_feedback_has_flight_kind_and_pending_stops_deduplicate() {
        assert_eq!(
            FlightKind::of(&Action::WriteFeedback {
                step: 2,
                attempt: 3,
                from: "prev".into(),
                reason: "boom".into(),
            }),
            Some(FlightKind::WriteFeedback(2, 3))
        );
        let mut q: VecDeque<String> = VecDeque::new();
        for a in ["s1", "s2", "s1", "s2", "s3"] {
            if !q.iter().any(|x| x == a) {
                q.push_back(a.into());
            }
        }
        assert_eq!(q.into_iter().collect::<Vec<_>>(), vec!["s1", "s2", "s3"]);
    }

    #[test]
    fn max_concurrent_agents_counts_running_and_open_excludes_done_and_queues_fifo() {
        let home = std::env::temp_dir().join(format!("pa-engine-conc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        // Stricter node config (1) overrides pipeline cap (3).
        std::fs::write(
            home.join("config.toml"),
            "[pipeline]\nmax_concurrent_agents = 1\n",
        )
        .unwrap();
        let m = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
        let mut e = Engine::new(m);

        let mk_run = |id: &str, state0: StepState, state1: StepState| -> Run {
            let json = format!(
                r#"{{
                  "v": 1, "id": "{id}",
                  "pipeline": {{
                    "name": "p",
                    "max_concurrent_agents": 3,
                    "step": [
                      {{"id": "a", "agent": "claude", "parallel": "g"}},
                      {{"id": "sh", "run": "true", "parallel": "g"}}
                    ]
                  }},
                  "roles": [], "workdir": "/p", "state": "running", "cursor": 0,
                  "steps": [
                    {{"attempt": 0, "state": "pending"}},
                    {{"attempt": 0, "state": "pending"}}
                  ],
                  "history": [], "created_at": "2026-11-05T10:00:00Z"
                }}"#
            );
            let mut r: Run = serde_json::from_str(&json).unwrap();
            r.steps[0].state = state0;
            r.steps[1].state = state1;
            r
        };

        let p1 = home.join("r1.json");
        let p2 = home.join("r2.json");
        let p3 = home.join("r3.json");
        e.active.insert(
            p1.clone(),
            mk_run(
                "r1",
                StepState::Done {
                    assignment: Some("done-a".into()),
                    ended_at: String::new(),
                },
                StepState::Pending,
            ),
        );
        e.active.insert(
            p2.clone(),
            mk_run(
                "r2",
                StepState::Starting {
                    assignment: "wait-a".into(),
                },
                StepState::Starting {
                    assignment: "sh-2".into(),
                },
            ),
        );
        e.active.insert(
            p3.clone(),
            mk_run(
                "r3",
                StepState::Starting {
                    assignment: "wait-b".into(),
                },
                StepState::Pending,
            ),
        );

        // Done session in r1 does NOT consume a concurrency slot.
        assert_eq!(e.active_local_agent_counts().0, 0);
        assert!(e.can_open_local_agent(&p2, 0, "wait-a"));

        // Mark r1 step 0 as Running -> fills node cap of 1.
        e.active.get_mut(&p1).unwrap().steps[0].state = StepState::Running {
            assignment: "run-a".into(),
            since: String::new(),
        };
        assert_eq!(e.active_local_agent_counts().0, 1);
        assert!(!e.can_open_local_agent(&p2, 0, "wait-a"));
        // Shell step in r2 is NOT throttled.
        assert!(e.can_open_local_agent(&p2, 1, "sh-2"));

        // start_step_action queues r2 and r3 in FIFO order without blocking shell step.
        assert!(matches!(
            e.start_step_action(
                &p2,
                Action::OpenStep {
                    step: 0,
                    assignment: "wait-a".into(),
                },
                VecDeque::new(),
            ),
            StartOutcome::Skipped
        ));
        assert!(matches!(
            e.start_step_action(
                &p3,
                Action::OpenStep {
                    step: 0,
                    assignment: "wait-b".into(),
                },
                VecDeque::new(),
            ),
            StartOutcome::Skipped
        ));
        assert_eq!(e.agent_wait_queue.len(), 2);
        assert_eq!(e.agent_wait_queue[0].2, "wait-a");
        assert_eq!(e.agent_wait_queue[1].2, "wait-b");

        // Free r1 slot -> FIFO head `wait-a` is dispatched (enters in_flight as OpenStep) while `wait-b` stays queued.
        e.active.get_mut(&p1).unwrap().steps[0].state = StepState::Done {
            assignment: Some("run-a".into()),
            ended_at: String::new(),
        };
        e.drain_agent_wait_queue();
        assert_eq!(
            e.in_flight.get(&p2).map(|f| &f.kind),
            Some(&FlightKind::OpenStep(0, "wait-a".into()))
        );
        assert_eq!(e.active_local_agent_counts().0, 1);
        assert_eq!(e.agent_wait_queue.len(), 1);
        assert_eq!(e.agent_wait_queue[0].2, "wait-b");
        let _ = std::fs::remove_dir_all(&home);
    }
}
