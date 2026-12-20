//! The pure transition function of a run (§5.3, T3 of the plan). No IO and no clock: time
//! comes in only through [`Event::Now`] and is kept in [`Run::now`].
//!
//! Only the engine moves a step to `Running`, as it executes `OpenStep` (→ `Running { since:
//! <its clock> }`); `next` only shifts that `since` by a hold's length (`release`).
//! `Starting` comes from the engine for a new assignment (executing `CreateStep`),
//! and from `next` itself when a step is reopened with its previous assignment (`reopen`:
//! going back, or restarting a step that has one).

use super::spec::{find_role, AGENT_TIMEOUT, DEFAULT_MAX_ATTEMPTS, RUN_TIMEOUT};
use super::{Action, Event, HistoryItem, Run, RunState, StepKind, StepState};
use crate::time::secs;
use protoagent_protocol::NewAssignment;

/// Appended to the prompt of an agent step; `{run_dir}` and `{step}` are filled in.
pub const STEP_CONTRACT: &str = "When the step is complete, write a summary for the next step \
to `{run_dir}/handoff-{step}.md` and run `protoagent handoff`. If you cannot complete it, run \
`protoagent handoff --blocked \"<reason>\"`.";

/// Lets an agent step run `protoagent handoff` without a permission prompt.
pub const HANDOFF_ALLOW: &str = "Bash(protoagent handoff:*)";

/// Added to the contract of a headless step: nobody answers a permission prompt there, and
/// Claude checks each part of `a && b | c` on its own, so a compound command is denied when
/// any part is not allowed (seen in the experiment, `research/context-permissions.md`).
/// Extra contract appended to headless pipeline step prompts. Permission prompts route to
/// protoagent's queue and feed view via `--permission-prompt-tool stdio`.
pub const HEADLESS_CONTRACT: &str = "This is a headless pipeline step: permission prompts are answered by the operator in protoagent; run `protoagent handoff` when the step is complete.";

/// Step `step` runs headless: marked so, in a run whose client allowed it.
pub fn headless(run: &Run, step: usize) -> bool {
    run.headless && run.pipeline.steps[step].headless
}

const HISTORY_CAP: usize = 500;

/// `<workdir>/.protoagent/runs/<run_id>`
pub fn run_dir(run: &Run) -> String {
    format!("{}/.protoagent/runs/{}", run.workdir, run.id)
}

/// The prompt of agent step `step` (§3.2): its template with paths substituted, plus
/// [`STEP_CONTRACT`]. Empty for run and gate steps.
pub fn render_prompt(run: &Run, step: usize) -> String {
    let template = match &run.pipeline.steps[step].kind {
        StepKind::Role { role } => find_role(&run.roles, role).map_or("", |r| r.prompt.as_str()),
        StepKind::Agent { prompt, .. } => prompt.as_str(),
        StepKind::Run { .. } | StepKind::Gate { .. } => return String::new(),
    };
    let dir = run_dir(run);
    let id = &run.pipeline.steps[step].id;
    // the nearest earlier step that ended with a session (a gate leaves no handoff)
    // and whose handoff file exists (or was not yet checked on disk)
    let handoff = run.steps[..step]
        .iter()
        .zip(&run.pipeline.steps)
        .rev()
        .find(|(s, _)| {
            matches!(
                s.state,
                StepState::Done {
                    assignment: Some(_),
                    ..
                }
            ) && s.has_handoff != Some(false)
        })
        .map(|(_, p)| format!("{dir}/handoff-{}.md", p.id))
        .unwrap_or_default();
    let attempt = run.steps[step].attempt;
    let feedback = if attempt > 0 {
        format!("{dir}/feedback-{id}-{attempt}.md")
    } else {
        String::new()
    };
    let body = template
        .replace("{task}", &format!("{dir}/task.md"))
        .replace("{handoff}", &handoff)
        .replace("{feedback}", &feedback)
        .replace("{run_dir}", &dir)
        .replace("{base}", &run.base);
    let mut contract = STEP_CONTRACT
        .replace("{run_dir}", &dir)
        .replace("{step}", id);
    if run.pipeline.steps[step].verdict {
        contract = format!(
            "{contract} This step requires a verdict: run `protoagent handoff --verdict ok` or \
             `protoagent handoff --verdict reject --finding \"<issue>\"` \
             (or `--findings-file {dir}/findings.json`)."
        );
    }
    if headless(run, step) {
        contract = format!("{contract} {HEADLESS_CONTRACT}");
    }
    if body.is_empty() {
        contract
    } else {
        format!("{body}\n\n{contract}")
    }
}

/// Pure transition: no IO, no clock. Same `(run, event)` gives the same result, and an event
/// applied twice leaves the run as one application does (replays after a crash are safe).
pub fn next(run: &Run, ev: &Event) -> (Run, Vec<Action>) {
    let mut t = Step {
        r: run.clone(),
        acts: Vec::new(),
    };
    t.apply(ev);
    (t.r, t.acts)
}

/// One transition in progress.
struct Step {
    r: Run,
    acts: Vec<Action>,
}

impl Step {
    fn now(&self) -> String {
        if self.r.now.is_empty() {
            self.r.created_at.clone()
        } else {
            self.r.now.clone()
        }
    }

    fn id(&self, i: usize) -> String {
        self.r.pipeline.steps[i].id.clone()
    }

    fn cur(&self) -> &StepState {
        &self.r.steps[self.r.cursor].state
    }

    /// The assignment of the current step while its session may be alive.
    fn live(&self) -> Option<String> {
        match self.cur() {
            StepState::Starting { assignment } | StepState::Running { assignment, .. } => {
                Some(assignment.clone())
            }
            _ => None,
        }
    }

    fn is_running(&self, a: &str) -> bool {
        matches!(self.cur(), StepState::Running { assignment, .. } if assignment == a)
    }

    fn log(&mut self, step: Option<usize>, event: &str, detail: &str) {
        let (step, attempt) = match step {
            Some(i) => (self.id(i), self.r.steps[i].attempt),
            None => (String::new(), 0),
        };
        let item = HistoryItem {
            at: self.now(),
            step,
            attempt,
            event: event.into(),
            detail: detail.into(),
        };
        // a replayed event (Recover twice) must not double the history
        if self.r.history.last() == Some(&item) {
            return;
        }
        self.r.history.push(item);
        let over = self.r.history.len().saturating_sub(HISTORY_CAP);
        self.r.history.drain(..over);
    }

    fn notify(&mut self, text: String) {
        self.acts
            .push(Action::Notify(format!("{}: {text}", self.r.pipeline.name)));
    }

    fn stop_live(&mut self) {
        if let Some(assignment) = self.live() {
            self.acts.push(Action::Stop { assignment });
        }
    }

    fn stop_all(&mut self) {
        let mut seen = std::collections::BTreeSet::new();
        for s in &self.r.steps {
            if let Some(a) = s.state.assignment() {
                if seen.insert(a.to_string()) {
                    self.acts.push(Action::Stop {
                        assignment: a.to_string(),
                    });
                }
            }
            if let Some(a) = s.prev_assignment.as_deref() {
                if seen.insert(a.to_string()) {
                    self.acts.push(Action::Stop {
                        assignment: a.to_string(),
                    });
                }
            }
        }
    }

    fn release_step_wait(&mut self, i: usize) {
        let since = std::mem::take(&mut self.r.steps[i].waiting_since);
        let (Some(from), Some(to)) = (secs(&since), secs(&self.now())) else {
            return;
        };
        let d = (to - from).max(0);
        self.r.held_secs += d;
        if let StepState::Running { since, .. } = &mut self.r.steps[i].state {
            if let Some(s) = secs(since) {
                *since = rfc3339(s + d);
            }
        }
    }

    fn apply(&mut self, ev: &Event) {
        use RunState::{Aborted, Done, Failed, Paused, Running};
        if matches!(self.r.state, Done | Failed | Aborted) || self.r.cursor >= self.r.steps.len() {
            return;
        }
        let running = self.r.state == Running;
        let i = self.r.cursor;
        match ev {
            Event::Now(t) => {
                self.r.now = t.clone();
                if running {
                    self.check_deadlines();
                }
            }
            Event::Tree(hash) => {
                self.r.tree = hash.clone();
            }
            Event::Verdict {
                assignment,
                verdict,
            } => {
                if self.is_running(assignment) {
                    self.r.steps[i].verdict = Some(verdict.clone());
                    if verdict.ok {
                        self.log(Some(i), "verdict_ok", "");
                    } else {
                        let detail = verdict.format_reason();
                        self.log(Some(i), "verdict_reject", &detail);
                    }
                }
            }
            Event::Handoff { assignment } => {
                if self.is_running(assignment) {
                    let requires_verdict = self.r.pipeline.steps[i].verdict;
                    match (requires_verdict, self.r.steps[i].verdict.clone()) {
                        (true, None) => self.fail("no verdict"),
                        (_, Some(v)) if !v.ok => {
                            let reason = v.format_reason();
                            self.fail(&reason);
                        }
                        _ => self.finish(Some(assignment.clone()), "handoff"),
                    }
                }
            }
            Event::Blocked { assignment, reason } => {
                let current = self.live().as_deref() == Some(assignment.as_str())
                    // a failed CreateStep has no assignment yet
                    || (assignment.is_empty() && *self.cur() == StepState::Pending);
                if current {
                    self.fail(reason);
                }
            }
            Event::Session {
                assignment,
                alive,
                idle,
                waiting,
                exit_code,
            } => {
                if !self.is_running(assignment) {
                    return;
                }
                if *alive {
                    if *waiting {
                        if running && self.r.steps[i].waiting_since.is_empty() {
                            self.r.steps[i].waiting_since = self.now();
                        }
                    } else if !self.r.steps[i].waiting_since.is_empty() {
                        self.release_step_wait(i);
                    }
                    // feedback goes in only now, so it cannot land in a permission dialog
                    if running && *idle && !*waiting {
                        if let Some(text) = self.r.steps[i].pending_input.take() {
                            let assignment = assignment.clone();
                            self.acts.push(Action::Input { assignment, text });
                        }
                    }
                    return;
                }
                self.release_step_wait(i);
                let is_run = matches!(self.r.pipeline.steps[i].kind, StepKind::Run { .. });
                match (is_run, exit_code) {
                    (true, Some(0)) => self.finish(Some(assignment.clone()), "exited"),
                    (true, Some(c)) => self.fail(&format!("exit code {c}")),
                    (true, None) => self.fail("exited without exit code"),
                    (false, _) => self.fail("session exited without handoff"),
                }
            }
            Event::Approve => {
                if running && matches!(self.cur(), StepState::Gate { .. }) {
                    self.release();
                    self.finish(None, "approved");
                }
            }
            Event::Reject { reason } => {
                if running && matches!(self.cur(), StepState::Gate { .. }) {
                    self.release();
                    self.log(Some(i), "rejected", reason);
                    self.fail(reason);
                }
            }
            Event::Retry => {
                if self.r.state == Paused && matches!(self.cur(), StepState::Failed { .. }) {
                    self.r.state = Running;
                    self.release();
                    self.log(Some(i), "retry", "");
                    self.restart(i);
                }
            }
            Event::Skip => {
                if self.r.state == Paused {
                    self.release_step_wait(i);
                    self.stop_live();
                    let assignment = match self.cur() {
                        StepState::Starting { assignment }
                        | StepState::Running { assignment, .. } => Some(assignment.clone()),
                        StepState::Done { assignment, .. }
                        | StepState::Failed { assignment, .. } => assignment.clone(),
                        StepState::Pending | StepState::Gate { .. } => None,
                    };
                    self.r.steps[i].state = StepState::Done {
                        assignment,
                        ended_at: self.now(),
                    };
                    self.r.steps[i].tree = self.r.tree.clone();
                    self.r.steps[i].skipped = true;
                    self.r.state = Running;
                    self.release();
                    self.log(Some(i), "skipped", "");
                    self.advance();
                }
            }
            Event::Pause => {
                if running {
                    self.release_step_wait(i);
                    self.r.state = Paused;
                    self.hold();
                    self.log(None, "paused", "");
                }
            }
            Event::Resume => {
                // a failed step waits for Retry or Skip
                if self.r.state == Paused && !matches!(self.cur(), StepState::Failed { .. }) {
                    self.r.state = Running;
                    // an open gate stays held until Approve / Reject
                    if !matches!(self.cur(), StepState::Gate { .. }) {
                        self.release();
                    }
                    self.log(None, "resumed", "");
                    self.recover();
                }
            }
            Event::Abort => {
                self.stop_all();
                self.r.state = Aborted;
                self.log(None, "aborted", "");
            }
            Event::Recover => {
                if running {
                    self.recover();
                }
            }
        }
    }

    /// Re-issue what the current step needs to make progress; a no-op when it is under way.
    fn recover(&mut self) {
        let i = self.r.cursor;
        match self.cur().clone() {
            StepState::Pending => self.start(i),
            StepState::Starting { assignment } => self.acts.push(Action::OpenStep {
                step: i,
                assignment,
            }),
            StepState::Gate { .. } => self.notify_gate(i),
            StepState::Done { .. } => self.advance(),
            StepState::Running { .. } | StepState::Failed { .. } => {}
        }
    }

    /// The current step succeeded. While paused the run holds; Resume advances it.
    fn finish(&mut self, assignment: Option<String>, event: &str) {
        let i = self.r.cursor;
        self.release_step_wait(i);
        self.r.steps[i].state = StepState::Done {
            assignment,
            ended_at: self.now(),
        };
        self.r.steps[i].tree = self.r.tree.clone();
        self.r.steps[i].skipped = false;
        self.log(Some(i), event, "");
        if self.r.state == RunState::Running {
            self.advance();
        }
    }

    fn advance(&mut self) {
        let i = self.r.cursor;
        if i + 1 < self.r.steps.len() {
            self.start(i + 1);
        } else {
            self.r.state = RunState::Done;
            self.log(None, "done", "");
            self.stop_all();
            self.notify("done".into());
        }
    }

    fn notify_gate(&mut self, i: usize) {
        if let StepKind::Gate { gate } = &self.r.pipeline.steps[i].kind {
            let text = gate.clone();
            self.notify(text);
        }
    }

    fn check_requires(&self, i: usize) -> Option<String> {
        fn short(h: &str) -> &str {
            if h.is_empty() {
                "none"
            } else {
                &h[..h.len().min(7)]
            }
        }
        for req in &self.r.pipeline.steps[i].requires {
            let Some(j) = self.r.pipeline.steps[..i].iter().position(|s| &s.id == req) else {
                return Some(format!("missing: {req} is not done"));
            };
            if !matches!(self.r.steps[j].state, StepState::Done { .. }) {
                return Some(format!("missing: {req} is not done"));
            }
            if self.r.steps[j].tree != self.r.tree {
                return Some(format!(
                    "stale: {req} was checked on {}, the tree is now {}",
                    short(&self.r.steps[j].tree),
                    short(&self.r.tree),
                ));
            }
            if self.r.pipeline.steps[j].verdict
                && !self.r.steps[j].skipped
                && !self.r.steps[j].verdict.as_ref().is_some_and(|v| v.ok)
            {
                return Some(format!("verdict: {req} did not pass review"));
            }
        }
        None
    }

    /// Start step `i` from scratch.
    fn start(&mut self, i: usize) {
        self.r.cursor = i;
        if let Some(reason) = self.check_requires(i) {
            return self.fail(&reason);
        }
        if matches!(self.r.pipeline.steps[i].kind, StepKind::Gate { .. }) {
            self.r.steps[i].state = StepState::Gate { since: self.now() };
            self.hold();
            self.log(Some(i), "gate", "");
            self.notify_gate(i);
            return;
        }
        if let Some(assignment) = self.r.steps[i].prev_assignment.take() {
            return self.reopen(i, assignment);
        }
        self.r.steps[i].state = StepState::Pending;
        match self.spec(i) {
            Some(spec) => {
                if self.r.pipeline.worktree && self.r.worktree.is_empty() {
                    self.acts.push(Action::CreateWorktree);
                }
                self.acts.push(Action::CreateStep { step: i, spec });
                self.log(Some(i), "started", "");
            }
            // `parse` rejects unknown roles; a run.json edited by hand can still have one
            None => self.fail("unknown role"),
        }
    }

    /// Start step `i` again, reusing its session when it had one.
    fn restart(&mut self, i: usize) {
        let assignment = match &self.r.steps[i].state {
            StepState::Done { assignment, .. } | StepState::Failed { assignment, .. } => {
                assignment.clone()
            }
            _ => None,
        };
        match assignment {
            Some(assignment) => self.reopen(i, assignment),
            None => self.start(i),
        }
    }

    /// Make `assignment` the session of step `i` again.
    fn reopen(&mut self, i: usize, assignment: String) {
        self.r.cursor = i;
        if let Some(reason) = self.check_requires(i) {
            return self.fail(&reason);
        }
        self.r.steps[i].state = StepState::Starting {
            assignment: assignment.clone(),
        };
        self.log(Some(i), "started", "");
        self.acts.push(Action::OpenStep {
            step: i,
            assignment,
        });
    }

    /// Start holding the run's clock (pause, gate); a hold already under way keeps its start.
    fn hold(&mut self) {
        if self.r.held_since.is_empty() {
            self.r.held_since = self.now();
        }
    }

    /// End the hold: its length extends the run deadline and shifts the running step's `since`.
    fn release(&mut self) {
        let since = std::mem::take(&mut self.r.held_since);
        let (Some(from), Some(to)) = (secs(&since), secs(&self.now())) else {
            return;
        };
        let d = (to - from).max(0);
        self.r.held_secs += d;
        if let StepState::Running { since, .. } = &mut self.r.steps[self.r.cursor].state {
            if let Some(s) = secs(since) {
                *since = rfc3339(s + d);
            }
        }
    }

    /// The assignment of agent / run step `i`; None for a gate or an unknown role.
    fn spec(&self, i: usize) -> Option<NewAssignment> {
        let step = &self.r.pipeline.steps[i];
        let mut spec = match &step.kind {
            StepKind::Role { role } => find_role(&self.r.roles, role)?.assignment(),
            StepKind::Agent {
                agent,
                args,
                mem_max,
                ..
            } => NewAssignment {
                agent: agent.clone(),
                args: args.clone(),
                mem_max: mem_max.clone(),
                ..Default::default()
            },
            StepKind::Run { run } => NewAssignment {
                agent: "sh".into(),
                prompt: run.clone(),
                ..Default::default()
            },
            StepKind::Gate { .. } => return None,
        };
        let run: String = self.r.id.chars().take(4).collect();
        spec.name = format!("{}·{run}: {}", self.r.pipeline.name, step.id);
        spec.unique_name = true;
        // the engine places the step in the run's worktree
        spec.worktree = false;
        let kind = crate::agent::AgentKind::from_name(&spec.agent);
        let caps = kind.caps();
        if spec.agent != "sh" && caps.user_prompt {
            spec.prompt = render_prompt(&self.r, i);
            // run_dir lies outside the worktree; without --add-dir acceptEdits asks for the
            // handoff file, without the allowlist Claude asks before `protoagent handoff`
            if caps.pipeline_add_dir {
                spec.args.extend(["--add-dir".into(), run_dir(&self.r)]);
            }
            if caps.pipeline_allowed_tools {
                spec.args
                    .extend(["--allowedTools".into(), HANDOFF_ALLOW.into()]);
            }
            if headless(&self.r, i) {
                spec.headless = true;
            }
        }
        Some(spec)
    }

    /// The current step failed: return via `on_fail` while attempts last, else pause.
    fn fail(&mut self, reason: &str) {
        let i = self.r.cursor;
        self.release_step_wait(i);
        let assignment = match self.cur() {
            StepState::Starting { assignment } | StepState::Running { assignment, .. } => {
                Some(assignment.clone())
            }
            _ => None,
        };
        self.r.steps[i].state = StepState::Failed {
            assignment,
            reason: reason.into(),
        };
        self.log(Some(i), "failed", reason);
        if self.r.state != RunState::Running {
            return;
        }
        let step = &self.r.pipeline.steps[i];
        let target = step
            .on_fail
            .as_ref()
            .and_then(|id| self.r.pipeline.steps[..i].iter().position(|s| &s.id == id));
        let max = step.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS);
        if let Some(t) = target {
            if self.r.steps[t].attempt < max {
                return self.go_back(t, reason);
            }
        }
        self.r.state = RunState::Paused;
        self.hold();
        self.log(None, "paused", reason);
        let id = self.id(i);
        self.notify(format!("step `{id}` failed: {reason}"));
    }

    /// Loop back from the current step to earlier step `t` (§9 T3).
    fn go_back(&mut self, t: usize, reason: &str) {
        let i = self.r.cursor;
        let from = self.id(i);
        self.r.steps[t].attempt += 1;
        let attempt = self.r.steps[t].attempt;
        self.acts.push(Action::WriteFeedback {
            step: t,
            attempt,
            from: from.clone(),
            reason: reason.into(),
        });
        for s in &mut self.r.steps[t + 1..=i] {
            if let StepState::Done {
                assignment: Some(a),
                ..
            }
            | StepState::Failed {
                assignment: Some(a),
                ..
            } = &s.state
            {
                s.prev_assignment = Some(a.clone());
            }
            s.state = StepState::Pending;
            s.has_handoff = None;
            s.waiting_since.clear();
            s.tree.clear();
            s.skipped = false;
            s.verdict = None;
        }
        self.r.steps[t].verdict = None;
        self.log(Some(t), "returned", &from);
        self.restart(t);
        let is_agent = matches!(
            self.r.pipeline.steps[t].kind,
            StepKind::Role { .. } | StepKind::Agent { .. }
        );
        if let (true, StepState::Starting { .. }) = (is_agent, self.cur()) {
            // a resumed session got its prompt long ago; tell it what failed. Stored, not sent:
            // it goes in as `Input` on the first idle, not waiting `Session` (survives a crash).
            let text = format!(
                "Step `{from}` failed: {reason}. Read {}/feedback-{}-{attempt}.md, fix it, then \
                 run `protoagent handoff`.",
                run_dir(&self.r),
                self.id(t)
            );
            self.r.steps[t].pending_input = Some(text);
        }
    }

    fn check_deadlines(&mut self) {
        let Some(now) = secs(&self.now()) else {
            return;
        };
        let waiting_held =
            secs(&self.r.steps[self.r.cursor].waiting_since).map_or(0, |w| (now - w).max(0));
        if let Some(created) = secs(&self.r.created_at) {
            // an open gate holds the clock too
            let holding = secs(&self.r.held_since).map_or(0, |h| (now - h).max(0));
            let held = self.r.held_secs + holding + waiting_held;
            if now >= created + i64::from(self.r.pipeline.max_minutes) * 60 + held {
                self.stop_all();
                self.r.state = RunState::Failed;
                let reason = format!("run exceeded {} min", self.r.pipeline.max_minutes);
                self.log(None, "failed", &reason);
                self.notify(reason);
                return;
            }
        }
        let StepState::Running { assignment, since } = self.cur().clone() else {
            return;
        };
        let step = &self.r.pipeline.steps[self.r.cursor];
        let limit = match (step.timeout, &step.kind) {
            (Some(d), _) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            (None, StepKind::Run { .. }) => RUN_TIMEOUT.as_secs() as i64,
            (None, _) => AGENT_TIMEOUT.as_secs() as i64,
        };
        if secs(&since).is_some_and(|s| now >= s.saturating_add(limit).saturating_add(waiting_held))
        {
            self.acts.push(Action::Stop { assignment });
            self.fail(&format!("timeout after {} min", limit / 60));
        }
    }
}

/// Unix seconds → `YYYY-MM-DDTHH:MM:SSZ`; the inverse of [`crate::time::secs`].
fn rfc3339(t: i64) -> String {
    // civil_from_days (Howard Hinnant)
    let (days, sod) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, mi, s) = (sod / 3600, sod % 3600 / 60, sod % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc3339_round_trips() {
        for s in [
            "2026-11-05T10:00:00Z",
            "2024-02-29T23:59:59Z",
            "1999-12-31T00:00:01Z",
        ] {
            assert_eq!(crate::time::secs(s).map(super::rfc3339).as_deref(), Some(s));
        }
    }

    #[test]
    fn secs_offsets() {
        assert_eq!(
            crate::time::secs("2026-11-05T10:00:00Z"),
            crate::time::secs("2026-11-05T12:00:00+02:00")
        );
        assert_eq!(
            crate::time::secs("2026-11-05T10:30:00Z")
                .zip(crate::time::secs("2026-11-05T10:00:00Z"))
                .map(|(a, b)| a - b),
            Some(1800)
        );
        assert_eq!(crate::time::secs("garbage"), None);
    }
}
