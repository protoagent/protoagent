//! The pure transition function of a run (§5.3, T3 of the plan). No IO and no clock: time
//! comes in only through [`Event::Now`] and is kept in [`Run::now`].
//!
//! Only the engine moves a step to `Running`, as it executes `OpenStep` (→ `Running { since:
//! <its clock> }`); `next` only shifts that `since` by a hold's length (`release`).
//! `Starting` comes from the engine for a new assignment (executing `CreateStep`),
//! and from `next` itself when a step is reopened with its previous assignment (`reopen`:
//! going back, or restarting a step that has one).

use super::spec::{find_role, JoinPolicy, AGENT_TIMEOUT, DEFAULT_MAX_ATTEMPTS, RUN_TIMEOUT};
use super::{Action, Event, HistoryItem, Run, RunState, StepKind, StepState};
use crate::time::secs;
use protoagent_protocol::NewAssignment;
use std::ops::Range;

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

/// Maximum bounded retries for `TurnErrorKind::RateLimit` on a single step attempt.
const MAX_RATE_LIMIT_RETRIES: u32 = 3;

const HISTORY_CAP: usize = 500;

/// Returns the contiguous slice `start..end` of steps sharing the same `parallel` group name
/// as `steps[start]`, or `start..start+1` for a regular sequential step.
pub fn group_range(steps: &[super::spec::Step], start: usize) -> Range<usize> {
    if start >= steps.len() {
        return start..start;
    }
    let Some(group) = steps[start].parallel.as_deref() else {
        return start..(start + 1);
    };
    let mut end = start + 1;
    while end < steps.len() && steps[end].parallel.as_deref() == Some(group) {
        end += 1;
    }
    start..end
}

/// Preceding parallel group range immediately before `step`, if `step` follows one.
fn preceding_group(steps: &[super::spec::Step], step: usize) -> Option<Range<usize>> {
    if step == 0 {
        return None;
    }
    let group = steps[step - 1].parallel.as_deref()?;
    let mut start = step - 1;
    while start > 0 && steps[start - 1].parallel.as_deref() == Some(group) {
        start -= 1;
    }
    Some(start..step)
}

/// `<workdir>/.protoagent/runs/<run_id>`
pub fn run_dir(run: &Run) -> String {
    format!("{}/.protoagent/runs/{}", run.workdir, run.id)
}

/// Expands `{?name}...{/name}` blocks: keeps the inner text when `value` is non-empty,
/// removes the entire block when `value` is empty. Stops on an unclosed `{?name}`.
fn expand_conditional(template: &str, name: &str, value: &str) -> String {
    let open = format!("{{?{name}}}");
    let close = format!("{{/{name}}}");
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(&close) else {
            out.push_str(&rest[start..]);
            return out;
        };
        if !value.is_empty() {
            out.push_str(&after_open[..end]);
        }
        rest = &after_open[end + close.len()..];
    }
    out.push_str(rest);
    out
}

/// The prompt of agent step `step` (§3.2): its template with paths substituted, plus
/// [`STEP_CONTRACT`]. Empty for run and gate steps.
pub fn render_prompt(run: &Run, step: usize) -> String {
    let dir = run_dir(run);
    let Some(body) = render_body(run, step, &dir) else {
        return String::new();
    };
    let id = &run.pipeline.steps[step].id;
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
    if run.pipeline.worktree {
        contract = format!(
            "{contract} Stay in the worktree directory; read and write files in `{dir}` by path without changing the shell working directory."
        );
    }
    if headless(run, step) {
        contract = format!("{contract} {HEADLESS_CONTRACT}");
    }
    if let Some(target) = run.pipeline.steps[step]
        .context
        .as_deref()
        .and_then(|c| c.strip_prefix("handoff:"))
    {
        let already_referenced = template(run, step).is_some_and(|t| t.contains("{handoff}"));
        if !already_referenced {
            contract = format!(
                "{contract} Read `{dir}/portable-handoff-{target}.md` for the portable handoff context from step `{target}`."
            );
        }
    }
    if !run.steps[step].context_file.is_empty() {
        let cf = &run.steps[step].context_file;
        contract = format!(
            "{contract} Previous attempt hit context overflow. Read `{cf}` for the portable handoff summary and continue this step."
        );
    }
    if body.is_empty() {
        contract
    } else {
        format!("{body}\n\n{contract}")
    }
}

/// The template of agent step `step` with its substitutions, for a run directory at `dir`; None
/// for run and gate steps.
fn render_body(run: &Run, step: usize, dir: &str) -> Option<String> {
    let template = template(run, step)?;
    let id = &run.pipeline.steps[step].id;
    // Explicit `context = "handoff:<target>"` overrides `{handoff}` to point at the
    // sanitized cross-agent portable handoff file.
    let explicit_handoff = run.pipeline.steps[step]
        .context
        .as_deref()
        .and_then(|c| c.strip_prefix("handoff:"))
        .map(|target| format!("{dir}/portable-handoff-{target}.md"));
    // the nearest earlier step that ended with a session (a gate leaves no handoff)
    // and whose handoff file exists (or was not yet checked on disk)
    let handoff = explicit_handoff.unwrap_or_else(|| {
        run.steps[..step]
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
            .unwrap_or_default()
    });
    let attempt = run.steps[step].attempt;
    let feedback = if attempt > 0 {
        format!("{dir}/feedback-{id}-{attempt}.md")
    } else {
        String::new()
    };
    let prev_range = preceding_group(&run.pipeline.steps, step);
    let handoffs = if let Some(ref rng) = prev_range {
        rng.clone()
            .filter_map(|idx| {
                let s = &run.steps[idx];
                if s.has_handoff != Some(false)
                    && matches!(
                        s.state,
                        StepState::Done {
                            assignment: Some(_),
                            ..
                        } | StepState::Failed {
                            assignment: Some(_),
                            ..
                        }
                    )
                {
                    Some(format!("{dir}/handoff-{}.md", run.pipeline.steps[idx].id))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        handoff.clone()
    };
    let findings = {
        let indices: Range<usize> = prev_range.unwrap_or(0..step);
        let mut lines = Vec::new();
        for idx in indices {
            if let Some(v) = &run.steps[idx].verdict {
                if !v.ok && !v.findings.is_empty() {
                    let sid = &run.pipeline.steps[idx].id;
                    for f in &v.findings {
                        lines.push(format!("- [{sid}] {f}"));
                    }
                }
            }
        }
        lines.join("\n")
    };
    let body = expand_conditional(template, "feedback", &feedback);
    let body = expand_conditional(&body, "handoff", &handoff);
    let body = expand_conditional(&body, "handoffs", &handoffs);
    let body = expand_conditional(&body, "findings", &findings);
    Some(
        body.replace("{task}", &format!("{dir}/task.md"))
            .replace("{handoffs}", &handoffs)
            .replace("{handoff}", &handoff)
            .replace("{findings}", &findings)
            .replace("{feedback}", &feedback)
            .replace("{run_dir}", dir)
            .replace("{base}", &run.base),
    )
}

/// The prompt of agent step `step` as written; None for run and gate steps.
fn template(run: &Run, step: usize) -> Option<&str> {
    match &run.pipeline.steps[step].kind {
        StepKind::Role { role } => {
            Some(find_role(&run.roles, role).map_or("", |r| r.prompt.as_str()))
        }
        StepKind::Agent { prompt, .. } => Some(prompt),
        StepKind::Run { .. } | StepKind::Gate { .. } => None,
    }
}

/// Step `step` as a run of its own, for the node that executes it. It carries what decides the
/// work; the limits, returns and order stay with `run`. The prompt is final except for
/// `{run_dir}`, which that node fills in, together with the id and the paths of the run. None for
/// a gate or an unknown role.
pub fn hand_over(run: &Run, step: usize) -> Option<Run> {
    let src = &run.pipeline.steps[step];
    let kind = match &src.kind {
        StepKind::Gate { .. } => return None,
        StepKind::Run { run } => StepKind::Run { run: run.clone() },
        StepKind::Role { .. } | StepKind::Agent { .. } => {
            let (agent, args, mem_max) = match &src.kind {
                StepKind::Agent {
                    agent,
                    args,
                    mem_max,
                    ..
                } => (agent, args, mem_max),
                StepKind::Role { role } => {
                    let r = find_role(&run.roles, role)?;
                    (&r.agent, &r.args, &r.mem_max)
                }
                _ => return None,
            };
            let mut prompt = render_body(run, step, "{run_dir}")?;
            let attempt = run.steps[step].attempt;
            // a session of this machine would get it as a message
            if attempt > 0 && !template(run, step)?.contains("{feedback}") {
                prompt += &format!(
                    "\n\nThe run came back to this step: read {{run_dir}}/feedback-{}-{attempt}.md \
                     and fix what it reports.",
                    src.id
                );
            }
            StepKind::Agent {
                agent: agent.clone(),
                args: args.clone(),
                prompt,
                mem_max: mem_max.clone(),
            }
        }
    };
    let spec = super::spec::Step {
        kind,
        on_fail: None,
        max_attempts: None,
        requires: Vec::new(),
        join: JoinPolicy::Collect,
        cacheable: false,
        holdout_dir: None,
        node: None,
        ..src.clone()
    };
    Some(Run {
        v: run.v,
        id: String::new(),
        pipeline: super::Pipeline {
            name: run.pipeline.name.clone(),
            description: String::new(),
            worktree: true,
            max_minutes: run.pipeline.max_minutes,
            max_usd: None,
            max_concurrent_agents: None,
            steps: vec![spec],
        },
        roles: Vec::new(),
        workdir: String::new(),
        worktree: String::new(),
        branch: String::new(),
        base: run.base.clone(),
        tree: String::new(),
        state: RunState::Running,
        cursor: 0,
        steps: vec![super::StepRun {
            attempt: run.steps[step].attempt,
            ..Default::default()
        }],
        history: Vec::new(),
        created_at: String::new(),
        now: String::new(),
        held_secs: 0,
        held_since: String::new(),
        headless: run.headless,
        replay_base_usd: 0.0,
        replay_stale: Vec::new(),
        ticket: String::new(),
        links: Default::default(),
    })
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

    fn group(&self) -> Range<usize> {
        group_range(&self.r.pipeline.steps, self.r.cursor)
    }

    fn is_parallel_group(&self) -> bool {
        self.group().len() > 1
    }

    /// Finds the step index in the active group whose running assignment matches `a`.
    fn find_running(&self, a: &str) -> Option<usize> {
        self.group().find(|&idx| {
            matches!(&self.r.steps[idx].state, StepState::Running { assignment, .. } if assignment == a)
        })
    }

    /// Finds the step index in the active group whose live (`Starting`/`Running`) assignment matches `a`.
    fn find_live(&self, a: &str) -> Option<usize> {
        self.group().find(|&idx| {
            matches!(
                &self.r.steps[idx].state,
                StepState::Starting { assignment } | StepState::Running { assignment, .. }
                if assignment == a
            )
        })
    }

    fn log(&mut self, step: Option<usize>, event: &str, detail: &str) {
        let i = step;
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
            spent: match i {
                Some(i) if event == "started" => self.r.steps[i].spend,
                _ => Default::default(),
            },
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
        let mut seen = std::collections::BTreeSet::new();
        for idx in self.group() {
            if let StepState::Starting { assignment } | StepState::Running { assignment, .. } =
                &self.r.steps[idx].state
            {
                if seen.insert(assignment.clone()) {
                    self.acts.push(Action::Stop {
                        assignment: assignment.clone(),
                    });
                }
            }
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
        // from the start of another member's wait on, that one counts the time for the run
        self.r.held_secs += self
            .group_waiting_since()
            .map_or(d, |w| (w.min(to) - from).max(0));
        if let StepState::Running { since, .. } = &mut self.r.steps[i].state {
            if let Some(s) = secs(since) {
                *since = rfc3339(s + d);
            }
        }
    }

    /// Since when a member of the active group waits for a human without a break.
    fn group_waiting_since(&self) -> Option<i64> {
        self.group()
            .filter_map(|idx| secs(&self.r.steps[idx].waiting_since))
            .min()
    }

    fn apply(&mut self, ev: &Event) {
        use RunState::{Aborted, Done, Failed, Paused, Running};
        if let Event::Replay {
            step,
            feedback,
            now,
        } = ev
        {
            return self.replay(*step, feedback, now);
        }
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
            Event::Link { key, value } => {
                if super::run::validate_link(key, value).is_err() {
                    return;
                }
                let can_insert =
                    self.r.links.contains_key(key) || self.r.links.len() < super::run::MAX_LINKS;
                if can_insert && self.r.links.get(key) != Some(value) {
                    self.r.links.insert(key.clone(), value.clone());
                    self.log(None, "linked", &format!("{key}={value}"));
                }
            }
            Event::Verdict {
                assignment,
                verdict,
            } => {
                if let Some(idx) = self.find_running(assignment) {
                    self.r.steps[idx].verdict = Some(verdict.clone());
                    if verdict.ok {
                        self.log(Some(idx), "verdict_ok", "");
                    } else {
                        self.r.steps[idx].tree = self.r.tree.clone();
                        let detail = verdict.format_reason();
                        self.log(Some(idx), "verdict_reject", &detail);
                    }
                }
            }
            Event::Handoff { assignment } => {
                if let Some(idx) = self.find_running(assignment) {
                    let requires_verdict = self.r.pipeline.steps[idx].verdict;
                    match (requires_verdict, self.r.steps[idx].verdict.clone()) {
                        (true, None) => self.fail_at(idx, "no verdict"),
                        (_, Some(v)) if !v.ok => {
                            let reason = v.format_reason();
                            self.fail_at(idx, &reason);
                        }
                        _ => self.finish_at(idx, Some(assignment.clone()), "handoff", ""),
                    }
                }
            }
            Event::Blocked { assignment, reason } => {
                if let Some(idx) = self.find_live(assignment) {
                    self.fail_at(idx, reason);
                } else if assignment.is_empty() {
                    let pending: Vec<usize> = self
                        .group()
                        .filter(|&idx| self.r.steps[idx].state == StepState::Pending)
                        .collect();
                    // the join waits for the last of them
                    for idx in pending {
                        self.fail_at(idx, reason);
                    }
                }
            }
            Event::ActionFailed { step, reason } => {
                if self.group().contains(step)
                    && matches!(
                        self.r.steps[*step].state,
                        StepState::Pending | StepState::Starting { .. }
                    )
                {
                    self.fail_at(*step, reason);
                }
            }
            Event::Session {
                assignment,
                alive,
                idle,
                waiting,
                exit_code,
            } => {
                let Some(idx) = self.find_running(assignment) else {
                    return;
                };
                if *alive {
                    if *waiting {
                        if running && self.r.steps[idx].waiting_since.is_empty() {
                            self.r.steps[idx].waiting_since = self.now();
                        }
                    } else if !self.r.steps[idx].waiting_since.is_empty() {
                        self.release_step_wait(idx);
                    }
                    // feedback goes in only now, so it cannot land in a permission dialog
                    let backoff_ready = self.r.steps[idx].retry_after.is_empty()
                        || secs(&self.r.steps[idx].retry_after)
                            .zip(secs(&self.now()))
                            .is_some_and(|(until, now)| now >= until);
                    if running && *idle && !*waiting && backoff_ready {
                        if let Some(text) = self.r.steps[idx].pending_input.take() {
                            self.r.steps[idx].retry_after.clear();
                            // what it reports from here on is work of the replay
                            self.r.replay_stale.retain(|a| a != assignment);
                            let assignment = assignment.clone();
                            self.acts.push(Action::Input { assignment, text });
                        }
                    }
                    return;
                }
                self.release_step_wait(idx);
                let is_run = matches!(self.r.pipeline.steps[idx].kind, StepKind::Run { .. });
                match (is_run, exit_code) {
                    (true, Some(0)) => self.finish_at(idx, Some(assignment.clone()), "exited", ""),
                    (true, Some(c)) => self.fail_at(idx, &format!("exit code {c}")),
                    (true, None) => self.fail_at(idx, "exited without exit code"),
                    (false, _) => self.fail_at(idx, "session exited without handoff"),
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
                if self.r.state == Paused {
                    let failed: Vec<usize> = self
                        .group()
                        .filter(|&idx| matches!(self.r.steps[idx].state, StepState::Failed { .. }))
                        .collect();
                    // the pause dropped the queued actions of the members not running yet
                    let unopened: Vec<usize> = self
                        .group()
                        .filter(|&idx| {
                            matches!(
                                self.r.steps[idx].state,
                                StepState::Pending | StepState::Starting { .. }
                            )
                        })
                        .collect();
                    if !failed.is_empty() {
                        let unchanged_reject = failed.iter().all(|&idx| {
                            self.r.pipeline.steps[idx].verdict
                                && self.r.steps[idx].verdict.as_ref().is_some_and(|v| !v.ok)
                                && !self.r.steps[idx].tree.is_empty()
                                && self.r.steps[idx].tree == self.r.tree
                        });
                        if unchanged_reject {
                            for idx in failed {
                                self.log(
                                    Some(idx),
                                    "retry_blocked",
                                    "tree unchanged since verdict reject; replay from the fix step instead",
                                );
                            }
                        } else {
                            self.r.state = Running;
                            self.release();
                            for idx in failed {
                                self.log(Some(idx), "retry", "");
                                self.restart_single(idx);
                                // keeps feedback that never reached the session
                                if self.r.steps[idx].pending_input.is_none()
                                    && matches!(self.r.steps[idx].state, StepState::Starting { .. })
                                {
                                    let why = format!(
                                        "Step `{}` starts again after it failed.",
                                        self.id(idx)
                                    );
                                    self.r.steps[idx].pending_input = self.again_text(idx, &why);
                                }
                            }
                            for idx in unopened {
                                match self.r.steps[idx].state.clone() {
                                    StepState::Starting { assignment } => {
                                        self.acts.push(Action::OpenStep {
                                            step: idx,
                                            assignment,
                                        });
                                    }
                                    _ => self.start_single(idx),
                                }
                            }
                        }
                    }
                }
            }
            Event::Skip => {
                if self.r.state == Paused {
                    let g = self.group();
                    for idx in g.clone() {
                        self.release_step_wait(idx);
                    }
                    self.stop_live();
                    let now = self.now();
                    for idx in g {
                        if matches!(self.r.steps[idx].state, StepState::Done { .. }) {
                            continue;
                        }
                        let assignment = match &self.r.steps[idx].state {
                            StepState::Starting { assignment }
                            | StepState::Running { assignment, .. } => Some(assignment.clone()),
                            StepState::Done { assignment, .. }
                            | StepState::Failed { assignment, .. } => assignment.clone(),
                            StepState::Pending | StepState::Gate { .. } => None,
                        };
                        self.r.steps[idx].state = StepState::Done {
                            assignment,
                            ended_at: now.clone(),
                        };
                        self.r.steps[idx].tree = self.r.tree.clone();
                        self.r.steps[idx].skipped = true;
                        self.log(Some(idx), "skipped", "");
                    }
                    self.r.state = Running;
                    self.release();
                    self.advance();
                }
            }
            Event::Pause => {
                if running {
                    for idx in self.group() {
                        self.release_step_wait(idx);
                    }
                    self.r.state = Paused;
                    self.hold();
                    self.log(None, "paused", "");
                }
            }
            Event::Resume => {
                // a failed step waits for Retry or Skip
                let any_failed = self
                    .group()
                    .any(|idx| matches!(self.r.steps[idx].state, StepState::Failed { .. }));
                if self.r.state == Paused && !any_failed {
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
            Event::Spend {
                assignment,
                reading,
            } => {
                if self.r.record_spend(assignment, reading) {
                    self.check_budget();
                }
            }
            Event::CacheHit {
                step,
                from_run,
                verdict,
                unverified,
            } => {
                if !running || !self.group().contains(step) {
                    return;
                }
                // a step reopened by a return keeps its session for the next one
                let assignment = match &self.r.steps[*step].state {
                    StepState::Pending => None,
                    StepState::Starting { assignment } => Some(assignment.clone()),
                    _ => return,
                };
                let s = &mut self.r.steps[*step];
                s.verdict = verdict.clone();
                s.unverified = unverified.clone();
                s.pending_input = None;
                self.finish_at(*step, assignment, "cached", &format!("from run {from_run}"));
            }
            Event::Unverified { assignment, items } => {
                if let Some(idx) = self.find_running(assignment) {
                    self.r.steps[idx].unverified = items.clone();
                }
            }
            Event::TurnError {
                assignment,
                kind,
                message,
                can_compact,
                session_alive,
            } => {
                if running {
                    if let Some(idx) = self.find_running(assignment) {
                        self.handle_turn_error(
                            idx,
                            assignment,
                            kind,
                            message,
                            *can_compact,
                            *session_alive,
                        );
                    }
                }
            }
            // handled above
            Event::Replay { .. } => {}
        }
    }

    /// Runs again from step `step` (§4.1): it and the later steps start over, the earlier ones
    /// keep their state. A step that had a session gets it back with a message, as on a return.
    fn replay(&mut self, step: usize, feedback: &str, now: &str) {
        let Ok(t) = self.r.replay_start(step) else {
            return;
        };
        self.r.now = now.to_string();
        let mut live = std::collections::BTreeSet::new();
        for i in t..self.r.steps.len() {
            let is_agent = self.is_agent(i);
            let id = self.id(i);
            let dir = run_dir(&self.r);
            let submit = self.submit_text(i);
            let reopens = is_agent && !self.on_node(i);
            let s = &mut self.r.steps[i];
            if let StepState::Starting { assignment } | StepState::Running { assignment, .. } =
                &s.state
            {
                live.insert(assignment.clone());
            }
            let protocol_fatal = matches!(
                &s.state,
                StepState::Failed { reason, .. } if reason.starts_with("protocol_fatal:")
            );
            if let Some(a) = s.state.assignment() {
                if protocol_fatal {
                    live.insert(a.to_string());
                    if !s.replaced_assignments.iter().any(|x| x == a) {
                        s.replaced_assignments.push(a.to_string());
                    }
                    s.prev_assignment = None;
                } else {
                    s.prev_assignment = Some(a.to_string());
                }
            }
            let with_feedback = i == t && !feedback.is_empty();
            s.attempt = u32::from(with_feedback);
            s.pending_input = (reopens && s.prev_assignment.is_some()).then(|| {
                if with_feedback {
                    format!(
                        "The run goes back to step `{id}` with feedback. Read \
                         {dir}/feedback-{id}-1.md, fix it, then run `protoagent handoff`."
                    )
                } else {
                    format!(
                        "The run is replayed: do step `{id}` again from the start by your first \
                         instructions, write a new {dir}/handoff-{id}.md and {submit}."
                    )
                }
            });
            s.state = StepState::Pending;
            s.has_handoff = None;
            s.waiting_since.clear();
            s.tree.clear();
            s.skipped = false;
            s.verdict = None;
            s.unverified.clear();
            s.last_feedback_hash.clear();
            s.rate_limit_retries = 0;
            s.retry_after.clear();
            s.fallback_used = false;
            s.overflow_recovered = false;
            s.context_file.clear();
            s.context_source_assignment = None;
            s.active_agent = None;
            s.active_model = None;
        }
        // a session at work would go on changing the worktree under the replayed step
        self.acts.extend(
            live.into_iter()
                .map(|assignment| Action::Stop { assignment }),
        );
        // the time and the money of the run so far do not count against the limits
        self.r.held_since.clear();
        if let (Some(from), Some(to)) = (secs(&self.r.created_at), secs(now)) {
            self.r.held_secs = (to - from).max(0);
        }
        self.r.replay_base_usd = self.r.total_usd();
        self.r.replay_stale = (self.r.steps.iter().zip(&self.r.pipeline.steps))
            .filter(|(_, p)| matches!(p.kind, StepKind::Role { .. } | StepKind::Agent { .. }))
            .filter_map(|(s, _)| s.state.assignment().or(s.prev_assignment.as_deref()))
            .map(str::to_owned)
            .collect();
        self.r.state = RunState::Running;
        self.log(Some(t), "replayed", feedback.lines().next().unwrap_or(""));
        if !feedback.is_empty() {
            self.acts.push(Action::WriteFeedback {
                step: t,
                attempt: 1,
                from: String::new(),
                reason: feedback.into(),
            });
        }
        self.start(t);
    }

    /// Fails the run once it spent more than `max_usd` since it started or was last replayed.
    fn check_budget(&mut self) {
        let Some(max) = self.r.pipeline.max_usd else {
            return;
        };
        let spent = self.r.total_usd() - self.r.replay_base_usd;
        if spent <= max {
            return;
        }
        self.stop_all();
        self.r.state = RunState::Failed;
        let reason = format!("run cost ${spent:.2} exceeded max_usd ${max:.2}");
        self.log(None, "failed", &reason);
        self.notify(reason);
    }

    /// Re-issue what the current step (or parallel group) needs to make progress; a no-op when
    /// it is under way.
    fn recover(&mut self) {
        let g = self.group();
        if g.len() > 1 {
            let mut any_pending_or_active = false;
            for idx in g.clone() {
                match self.r.steps[idx].state.clone() {
                    StepState::Pending => {
                        any_pending_or_active = true;
                        self.start_single(idx);
                    }
                    StepState::Starting { assignment } => {
                        any_pending_or_active = true;
                        self.acts.push(Action::OpenStep {
                            step: idx,
                            assignment,
                        });
                    }
                    StepState::Running { .. } | StepState::Gate { .. } => {
                        any_pending_or_active = true;
                    }
                    StepState::Done { .. } | StepState::Failed { .. } => {}
                }
            }
            if !any_pending_or_active {
                self.resolve_group_join();
            }
            return;
        }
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
        self.finish_at(self.r.cursor, assignment, event, "");
    }

    fn finish_at(&mut self, i: usize, assignment: Option<String>, event: &str, detail: &str) {
        self.release_step_wait(i);
        self.r.steps[i].retry_after.clear();
        self.r.steps[i].context_source_assignment = None;
        self.r.steps[i].state = StepState::Done {
            assignment,
            ended_at: self.now(),
        };
        self.r.steps[i].tree = self.r.tree.clone();
        self.r.steps[i].skipped = false;
        self.log(Some(i), event, detail);
        if self.r.state == RunState::Running {
            if self.is_parallel_group() {
                self.resolve_group_join();
            } else {
                self.advance();
            }
        }
    }

    fn advance(&mut self) {
        let next_idx = self.group().end;
        if next_idx < self.r.steps.len() {
            self.start(next_idx);
        } else {
            self.r.state = RunState::Done;
            self.log(None, "done", "");
            self.stop_all();
            self.notify("done".into());
        }
    }

    /// Evaluates the join barrier once every member of the active parallel group is terminal.
    fn resolve_group_join(&mut self) {
        let g = self.group();
        if g.clone().any(|idx| {
            !matches!(
                self.r.steps[idx].state,
                StepState::Done { .. } | StepState::Failed { .. }
            )
        }) {
            return;
        }
        let policy = self.r.pipeline.steps[g.start].join;
        let trees: Vec<&str> = g
            .clone()
            .filter_map(|idx| {
                let t = self.r.steps[idx].tree.as_str();
                (!t.is_empty()).then_some(t)
            })
            .collect();
        let mutated = trees.windows(2).any(|w| w[0] != w[1])
            || (!self.r.tree.is_empty() && trees.iter().any(|&t| t != self.r.tree));
        if mutated {
            let reason = "parallel group mutated worktree";
            self.r.state = RunState::Paused;
            self.hold();
            self.log(None, "paused", reason);
            self.notify(reason.into());
            return;
        }
        let total = g.len();
        let ok_count = g
            .clone()
            .filter(|&idx| matches!(self.r.steps[idx].state, StepState::Done { .. }))
            .count();
        let failed: Vec<(usize, String)> = g
            .clone()
            .filter_map(|idx| match &self.r.steps[idx].state {
                StepState::Failed { reason, .. } => Some((idx, reason.clone())),
                _ => None,
            })
            .collect();
        let passed = match policy {
            JoinPolicy::Collect => true,
            JoinPolicy::AllOk => failed.is_empty(),
            JoinPolicy::Majority => ok_count * 2 > total,
        };
        if passed {
            return self.advance();
        }
        let merged = failed
            .iter()
            .map(|(idx, r)| format!("[{}] {r}", self.id(*idx)))
            .collect::<Vec<_>>()
            .join("\n");
        // `on_fail` is the group's: a member that passed can bring it. The return is still blamed
        // on the first member that failed, whose reason comes first in `merged`.
        let on_fail = g.clone().rev().find_map(|idx| {
            let step = &self.r.pipeline.steps[idx];
            let target = step.on_fail.as_ref().and_then(|id| {
                self.r.pipeline.steps[..g.start]
                    .iter()
                    .position(|s| &s.id == id)
            })?;
            let max = step.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS);
            Some((target, max))
        });
        if let (Some((target, max)), Some(&(from_idx, _))) = (on_fail, failed.first()) {
            if self.r.steps[target].attempt < max {
                return self.go_back_from(from_idx, target, &merged);
            }
        }
        self.r.state = RunState::Paused;
        self.hold();
        self.log(None, "paused", &merged);
        let group_name = self.r.pipeline.steps[g.start]
            .parallel
            .clone()
            .unwrap_or_else(|| self.id(g.start));
        self.notify(format!("parallel group `{group_name}` failed: {merged}"));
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

    /// Start step `i` (or its entire contiguous `parallel` group) from scratch.
    fn start(&mut self, i: usize) {
        self.r.cursor = i;
        let g = group_range(&self.r.pipeline.steps, i);
        if g.len() > 1 {
            for idx in g {
                self.start_single(idx);
            }
            return;
        }
        self.start_single(i);
    }

    fn start_single(&mut self, i: usize) {
        if let Some(reason) = self.check_requires(i) {
            return self.fail_at(i, &reason);
        }
        if matches!(self.r.pipeline.steps[i].kind, StepKind::Gate { .. }) {
            self.r.steps[i].state = StepState::Gate { since: self.now() };
            self.hold();
            self.log(Some(i), "gate", "");
            self.notify_gate(i);
            return;
        }
        if let Some(assignment) = self.r.steps[i].prev_assignment.take() {
            if !self.on_node(i) {
                return self.reopen_at(i, assignment);
            }
            // ended there, or lost with the connection: then it may still work
            self.acts.push(Action::Stop { assignment });
        }
        if self.on_node(i) {
            // another session, whose cost starts at zero
            self.r.steps[i].spend.seen_usd = 0.0;
            self.r.steps[i].unverified.clear();
        }
        self.r.steps[i].state = StepState::Pending;
        match self.spec(i) {
            Some(spec) => {
                if self.r.pipeline.worktree
                    && self.r.worktree.is_empty()
                    && !self.acts.contains(&Action::CreateWorktree)
                {
                    self.acts.push(Action::CreateWorktree);
                }
                if let Some(target) = self.r.pipeline.steps[i]
                    .context
                    .as_deref()
                    .and_then(|c| c.strip_prefix("handoff:"))
                {
                    if let Some(target_idx) = self.r.pipeline.steps[..i]
                        .iter()
                        .position(|s| s.id == target)
                    {
                        if let Some(from_assignment) = self.r.steps[target_idx]
                            .state
                            .assignment()
                            .map(str::to_string)
                        {
                            let dest = format!("{}/portable-handoff-{target}.md", run_dir(&self.r));
                            let max_bytes = self.r.pipeline.steps[i]
                                .handoff_max_bytes
                                .unwrap_or(crate::handoff::DEFAULT_HANDOFF_MAX_BYTES);
                            self.acts.push(Action::WritePortableHandoff {
                                step: i,
                                from_assignment,
                                from_step_id: target.to_string(),
                                dest,
                                max_bytes,
                            });
                        }
                    }
                }
                if !self.r.steps[i].context_file.is_empty() {
                    if let Some(from_assignment) = self.r.steps[i].context_source_assignment.clone()
                    {
                        let max_bytes = self.r.pipeline.steps[i]
                            .handoff_max_bytes
                            .unwrap_or(crate::handoff::DEFAULT_HANDOFF_MAX_BYTES);
                        self.acts.push(Action::WritePortableHandoff {
                            step: i,
                            from_assignment,
                            from_step_id: self.id(i),
                            dest: self.r.steps[i].context_file.clone(),
                            max_bytes,
                        });
                    }
                }
                self.acts.push(Action::CreateStep { step: i, spec });
                self.log(Some(i), "started", "");
            }
            // `parse` rejects unknown roles; a run.json edited by hand can still have one
            None => self.fail_at(i, "unknown role"),
        }
    }

    fn is_agent(&self, i: usize) -> bool {
        matches!(
            self.r.pipeline.steps[i].kind,
            StepKind::Role { .. } | StepKind::Agent { .. }
        )
    }

    /// Step `i` runs on another node: each pass is a new session there, with the feedback in its
    /// prompt (`hand_over`), so there is nothing to reopen or to send a message to.
    fn on_node(&self, i: usize) -> bool {
        self.r.pipeline.steps[i].node.is_some()
    }

    /// How the agent of step `i` closes it.
    fn submit_text(&self, i: usize) -> &'static str {
        if self.r.pipeline.steps[i].verdict {
            "submit a new verdict with `protoagent handoff --verdict ok` or \
             `protoagent handoff --verdict reject --finding \"<issue>\"`"
        } else {
            "run `protoagent handoff`"
        }
    }

    /// The message for a reopened session of agent step `i`: its prompt and its earlier result
    /// are from a pass that is over, and only this tells it to work again. None: not an agent.
    fn again_text(&self, i: usize, why: &str) -> Option<String> {
        self.is_agent(i).then(|| {
            format!(
                "{why} Do step `{id}` again by your first instructions. Your earlier result is \
                 out of date: read the current files and check every earlier finding anew before \
                 you repeat it. Then write a new {dir}/handoff-{id}.md and {submit}.",
                id = self.id(i),
                dir = run_dir(&self.r),
                submit = self.submit_text(i),
            )
        })
    }

    /// Start step `i` again, reusing its session when it had one.
    fn restart(&mut self, i: usize) {
        self.r.cursor = i;
        self.restart_single(i);
    }

    fn restart_single(&mut self, i: usize) {
        self.r.steps[i].rate_limit_retries = 0;
        self.r.steps[i].retry_after.clear();
        self.r.steps[i].fallback_used = false;
        self.r.steps[i].overflow_recovered = false;
        self.r.steps[i].context_file.clear();
        self.r.steps[i].context_source_assignment = None;
        self.r.steps[i].active_agent = None;
        self.r.steps[i].active_model = None;
        if let StepState::Failed {
            assignment: Some(a),
            reason,
        } = &self.r.steps[i].state
        {
            if reason.starts_with("protocol_fatal:") {
                let old = a.clone();
                self.acts.push(Action::Stop {
                    assignment: old.clone(),
                });
                let replaced = &mut self.r.steps[i].replaced_assignments;
                if !replaced.iter().any(|x| x == &old) {
                    replaced.push(old);
                }
                self.r.steps[i].prev_assignment = None;
                self.r.steps[i].pending_input = None;
                self.start_single(i);
                return;
            }
        }
        let assignment = match &self.r.steps[i].state {
            StepState::Done { assignment, .. } | StepState::Failed { assignment, .. } => {
                assignment.clone()
            }
            _ => None,
        };
        match assignment {
            Some(assignment) if self.on_node(i) => {
                self.r.steps[i].prev_assignment = Some(assignment);
                self.start_single(i);
            }
            Some(assignment) => self.reopen_at(i, assignment),
            None => self.start_single(i),
        }
    }

    fn reopen_at(&mut self, i: usize, assignment: String) {
        if let Some(reason) = self.check_requires(i) {
            return self.fail_at(i, &reason);
        }
        self.r.steps[i].state = StepState::Starting {
            assignment: assignment.clone(),
        };
        self.r.steps[i].unverified.clear();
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

    /// End the hold: its length extends the run deadline and shifts `since` of the running step, or
    /// of every running member of a `parallel` group.
    fn release(&mut self) {
        let since = std::mem::take(&mut self.r.held_since);
        let (Some(from), Some(to)) = (secs(&since), secs(&self.now())) else {
            return;
        };
        let d = (to - from).max(0);
        self.r.held_secs += d;
        for idx in self.group() {
            if let StepState::Running { since, .. } = &mut self.r.steps[idx].state {
                if let Some(s) = secs(since) {
                    *since = rfc3339(s + d);
                }
            }
        }
    }

    /// The assignment of agent / run step `i`; None for a gate or an unknown role.
    fn spec(&self, i: usize) -> Option<NewAssignment> {
        self.spec_with_override(
            i,
            self.r.steps[i].active_agent.as_deref(),
            self.r.steps[i].active_model.as_deref(),
        )
    }

    fn spec_with_override(
        &self,
        i: usize,
        override_agent: Option<&str>,
        override_model: Option<&str>,
    ) -> Option<NewAssignment> {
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
        if let Some(agent) = override_agent {
            spec.agent = agent.to_string();
            // Do not carry vendor-specific flags (`--model`, `--permission-mode`, etc.) from the
            // primary step or role onto a different fallback agent.
            spec.args.clear();
        }
        let run: String = self.r.id.chars().take(4).collect();
        spec.name = format!("{}·{run}: {}", self.r.pipeline.name, step.id);
        spec.unique_name = true;
        // the engine places the step in the run's worktree
        spec.worktree = false;
        let builtin = crate::profiles::Profile::builtin(&spec.agent);
        let kind = builtin
            .as_ref()
            .map(|p| p.kind())
            .unwrap_or_else(|| crate::agent::AgentKind::from_name(&spec.agent));
        let caps = kind.caps();
        let use_headless = if override_agent.is_some() {
            self.r.headless && caps.headless
        } else {
            headless(&self.r, i)
        };
        if spec.agent != "sh" && (caps.user_prompt || use_headless) {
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
            if use_headless {
                spec.headless = true;
            }
        }
        let effective_model = if override_agent.is_some() {
            override_model
        } else {
            override_model.or(step.model.as_deref())
        };
        if let Some(model) = effective_model {
            if override_model.is_some() {
                let mut filtered = Vec::with_capacity(spec.args.len());
                let mut it = std::mem::take(&mut spec.args).into_iter();
                while let Some(a) = it.next() {
                    if a == "--model" {
                        let _ = it.next();
                        continue;
                    }
                    if a.starts_with("--model=") {
                        continue;
                    }
                    filtered.push(a);
                }
                spec.args = filtered;
            }
            if builtin.is_some() {
                let model_args = crate::backend::backend(kind).cli().model_args(model);
                if !model_args.is_empty() {
                    spec.args.extend(model_args);
                }
            }
        }
        Some(spec)
    }

    /// Pauses the run immediately without following `on_fail`, preventing retry storms on
    /// terminal turn errors (`Auth`, `LoopAborted`, `BudgetExceeded`, `ProtocolFatal`, etc.).
    fn escalate_pause(&mut self, i: usize, reason: &str) {
        self.release_step_wait(i);
        self.r.steps[i].retry_after.clear();
        let assignment = match &self.r.steps[i].state {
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
        self.r.state = RunState::Paused;
        self.hold();
        self.log(None, "paused", reason);
        let id = self.id(i);
        self.notify(format!("step `{id}` paused: {reason}"));
    }

    fn handle_turn_error(
        &mut self,
        idx: usize,
        assignment: &str,
        kind: &protoagent_protocol::events::TurnErrorKind,
        message: &str,
        can_compact: bool,
        session_alive: bool,
    ) {
        use protoagent_protocol::events::TurnErrorKind;
        match kind {
            TurnErrorKind::RateLimit { retry_after_ms } => {
                if session_alive && self.r.steps[idx].rate_limit_retries < MAX_RATE_LIMIT_RETRIES {
                    self.r.steps[idx].rate_limit_retries += 1;
                    let retries = self.r.steps[idx].rate_limit_retries;
                    let delay_secs = match retry_after_ms {
                        Some(ms) => ms.div_ceil(1000).clamp(1, 120),
                        None => (5u64).saturating_mul(1u64 << (retries - 1)),
                    };
                    if let Some(now_s) = secs(&self.now()) {
                        self.r.steps[idx].retry_after =
                            rfc3339(now_s.saturating_add(delay_secs as i64));
                    } else {
                        self.r.steps[idx].retry_after.clear();
                    }
                    self.r.steps[idx].pending_input = Some(
                        "Rate limit backoff elapsed; continue this step and run `protoagent handoff` when complete."
                            .into(),
                    );
                    let detail = format!(
                        "retry {retries}/{MAX_RATE_LIMIT_RETRIES} in {delay_secs}s: {message}"
                    );
                    self.log(Some(idx), "rate_limit_retry", &detail);
                } else {
                    self.escalate_pause(
                        idx,
                        &format!(
                            "rate_limit: retries exhausted ({}/{}): {message}",
                            self.r.steps[idx].rate_limit_retries, MAX_RATE_LIMIT_RETRIES
                        ),
                    );
                }
            }
            TurnErrorKind::ProviderOverloaded => {
                let fallback_agent = self.r.pipeline.steps[idx].fallback_agent.clone();
                let fallback_model = self.r.pipeline.steps[idx].fallback_model.clone();
                if !self.r.steps[idx].fallback_used {
                    if let Some(agent) = fallback_agent {
                        self.r.steps[idx].fallback_used = true;
                        self.r.steps[idx].active_agent = Some(agent.clone());
                        self.r.steps[idx].active_model = fallback_model.clone();
                        self.r.steps[idx].retry_after.clear();
                        self.r.steps[idx].rate_limit_retries = 0;
                        self.r.steps[idx].pending_input = None;
                        self.log(Some(idx), "fallback", &format!("agent={agent}"));
                        self.acts.push(Action::Stop {
                            assignment: assignment.to_string(),
                        });
                        if let Some(spec) =
                            self.spec_with_override(idx, Some(&agent), fallback_model.as_deref())
                        {
                            let replaced = &mut self.r.steps[idx].replaced_assignments;
                            if !replaced.iter().any(|x| x == assignment) {
                                replaced.push(assignment.to_string());
                            }
                            self.r.steps[idx].state = StepState::Pending;
                            self.r.steps[idx].prev_assignment = None;
                            self.acts.push(Action::CreateStep { step: idx, spec });
                            self.notify(format!(
                                "step `{}` switched to fallback agent `{agent}`",
                                self.id(idx)
                            ));
                        } else {
                            self.escalate_pause(
                                idx,
                                &format!("provider_overloaded: fallback `{agent}` unavailable"),
                            );
                        }
                        return;
                    }
                    if let Some(model) = fallback_model {
                        self.r.steps[idx].fallback_used = true;
                        self.r.steps[idx].active_model = Some(model.clone());
                        self.log(Some(idx), "fallback", &format!("model={model}"));
                        if session_alive {
                            self.acts.push(Action::SetModel {
                                assignment: assignment.to_string(),
                                model: model.clone(),
                            });
                            self.r.steps[idx].pending_input = Some(format!(
                                "Switched to fallback model `{model}` after provider overload. Continue this step and run `protoagent handoff` when complete."
                            ));
                        } else {
                            self.r.steps[idx].pending_input = None;
                            self.r.steps[idx].retry_after.clear();
                            self.r.steps[idx].rate_limit_retries = 0;
                            self.acts.push(Action::Stop {
                                assignment: assignment.to_string(),
                            });
                            if let Some(spec) = self.spec_with_override(idx, None, Some(&model)) {
                                let replaced = &mut self.r.steps[idx].replaced_assignments;
                                if !replaced.iter().any(|x| x == assignment) {
                                    replaced.push(assignment.to_string());
                                }
                                self.r.steps[idx].state = StepState::Pending;
                                self.r.steps[idx].prev_assignment = None;
                                self.acts.push(Action::CreateStep { step: idx, spec });
                                self.notify(format!(
                                    "step `{}` restarted on fallback model `{model}`",
                                    self.id(idx)
                                ));
                            } else {
                                self.escalate_pause(
                                    idx,
                                    &format!(
                                        "provider_overloaded: fallback model `{model}` unavailable"
                                    ),
                                );
                            }
                        }
                        return;
                    }
                }
                self.escalate_pause(idx, &format!("provider_overloaded: {message}"));
            }
            TurnErrorKind::ContextOverflow => {
                if !self.r.steps[idx].overflow_recovered && can_compact && session_alive {
                    self.r.steps[idx].overflow_recovered = true;
                    self.log(Some(idx), "context_compact", message);
                    self.acts.push(Action::Compact {
                        assignment: assignment.to_string(),
                    });
                    self.r.steps[idx].pending_input = Some(
                        "Context window was compacted after overflow. Continue this step and run `protoagent handoff` when complete."
                            .into(),
                    );
                } else if !self.r.steps[idx].overflow_recovered {
                    self.r.steps[idx].overflow_recovered = true;
                    let step_id = self.id(idx);
                    let dest = format!("{}/context-{step_id}.md", run_dir(&self.r));
                    let max_bytes = self.r.pipeline.steps[idx]
                        .handoff_max_bytes
                        .unwrap_or(crate::handoff::DEFAULT_HANDOFF_MAX_BYTES);
                    self.r.steps[idx].context_file = dest.clone();
                    self.r.steps[idx].context_source_assignment = Some(assignment.to_string());
                    self.r.steps[idx].pending_input = None;
                    self.r.steps[idx].retry_after.clear();
                    self.r.steps[idx].rate_limit_retries = 0;
                    self.log(Some(idx), "context_handoff", &dest);
                    self.acts.push(Action::Stop {
                        assignment: assignment.to_string(),
                    });
                    self.acts.push(Action::WritePortableHandoff {
                        step: idx,
                        from_assignment: assignment.to_string(),
                        from_step_id: step_id.clone(),
                        dest,
                        max_bytes,
                    });
                    self.r.steps[idx].state = StepState::Pending;
                    self.r.steps[idx].prev_assignment = None;
                    if let Some(spec) = self.spec(idx) {
                        let replaced = &mut self.r.steps[idx].replaced_assignments;
                        if !replaced.iter().any(|x| x == assignment) {
                            replaced.push(assignment.to_string());
                        }
                        self.acts.push(Action::CreateStep { step: idx, spec });
                        self.notify(format!(
                            "step `{step_id}` hit context overflow; restarting with portable handoff"
                        ));
                    } else {
                        self.escalate_pause(
                            idx,
                            &format!("context_overflow: cannot restart step: {message}"),
                        );
                    }
                } else {
                    self.escalate_pause(
                        idx,
                        &format!("context_overflow: recovery exhausted: {message}"),
                    );
                }
            }
            TurnErrorKind::LoopAborted => {
                self.escalate_pause(idx, &format!("loop_aborted: {message}"));
            }
            TurnErrorKind::BudgetExceeded => {
                self.escalate_pause(idx, &format!("budget_exceeded: {message}"));
            }
            TurnErrorKind::Auth => {
                self.escalate_pause(idx, &format!("auth: {message}"));
            }
            TurnErrorKind::ProtocolFatal => {
                self.acts.push(Action::Stop {
                    assignment: assignment.to_string(),
                });
                self.escalate_pause(idx, &format!("protocol_fatal: {message}"));
            }
            TurnErrorKind::ToolFailure => {
                self.fail_at(idx, &format!("tool_failure: {message}"));
            }
            TurnErrorKind::Cancelled => {}
        }
    }

    /// The current step failed: return via `on_fail` while attempts last, else pause.
    fn fail(&mut self, reason: &str) {
        self.fail_at(self.r.cursor, reason);
    }

    fn fail_at(&mut self, i: usize, reason: &str) {
        self.release_step_wait(i);
        let assignment = match &self.r.steps[i].state {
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
        if self.is_parallel_group() {
            return self.resolve_group_join();
        }
        let step = &self.r.pipeline.steps[i];
        let target = step
            .on_fail
            .as_ref()
            .and_then(|id| self.r.pipeline.steps[..i].iter().position(|s| &s.id == id));
        let max = step.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS);
        if let Some(t) = target {
            if self.r.steps[t].attempt < max {
                return self.go_back_from(i, t, reason);
            }
        }
        self.r.state = RunState::Paused;
        self.hold();
        self.log(None, "paused", reason);
        let id = self.id(i);
        self.notify(format!("step `{id}` failed: {reason}"));
    }

    /// Hash of the failure that sends the run back, equal when it repeats. The reason of a failed
    /// command is only its exit code, the same for every failure, so there the tree counts too:
    /// no progress means the retry changed nothing. None: a failed command without a tree.
    fn feedback_hash(&self, reason: &str) -> Option<String> {
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        let command = self.group().any(|idx| {
            matches!(self.r.pipeline.steps[idx].kind, StepKind::Run { .. })
                && matches!(self.r.steps[idx].state, StepState::Failed { .. })
        });
        let text = match (command, self.r.tree.as_str()) {
            (false, _) => reason,
            (true, "") => return None,
            (true, tree) => format!("{reason}\n{tree}"),
        };
        Some(super::cache::stable_hash(text.as_bytes()))
    }

    /// Loop back from step `i` to earlier step `t` (§9 T3), or pause when the last return to `t`
    /// was for the same failure.
    fn go_back_from(&mut self, i: usize, t: usize, reason: &str) {
        let from = self.id(i);
        let hash = self.feedback_hash(reason).unwrap_or_default();
        let target = &mut self.r.steps[t];
        if target.attempt >= 1 && !hash.is_empty() && target.last_feedback_hash == hash {
            let detail = "no progress: identical failure feedback";
            self.r.state = RunState::Paused;
            self.hold();
            self.log(None, "paused", detail);
            self.notify(format!("step `{from}` failed: {detail}"));
            return;
        }
        target.last_feedback_hash = hash;
        self.r.steps[t].attempt += 1;
        let attempt = self.r.steps[t].attempt;
        self.acts.push(Action::WriteFeedback {
            step: t,
            attempt,
            from: from.clone(),
            reason: reason.into(),
        });
        let end = i.max(self.group().end.saturating_sub(1));
        for s in &mut self.r.steps[t + 1..=end] {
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
            s.unverified.clear();
            s.rate_limit_retries = 0;
            s.retry_after.clear();
            s.fallback_used = false;
            s.overflow_recovered = false;
            s.context_file.clear();
            s.context_source_assignment = None;
            s.active_agent = None;
            s.active_model = None;
        }
        // the sessions of these steps are reopened too, and still hold their earlier result
        let why = format!(
            "Step `{from}` failed and the run went back to step `{}`, so the files may have \
             changed.",
            self.id(t)
        );
        for idx in t + 1..=end {
            let reopens = self.r.steps[idx].prev_assignment.is_some() && !self.on_node(idx);
            self.r.steps[idx].pending_input = if reopens {
                self.again_text(idx, &why)
            } else {
                None
            };
        }
        self.r.steps[t].verdict = None;
        self.r.steps[t].rate_limit_retries = 0;
        self.r.steps[t].retry_after.clear();
        self.r.steps[t].fallback_used = false;
        self.r.steps[t].overflow_recovered = false;
        self.r.steps[t].context_file.clear();
        self.r.steps[t].context_source_assignment = None;
        self.r.steps[t].active_agent = None;
        self.r.steps[t].active_model = None;
        self.log(Some(t), "returned", &from);
        self.restart(t);
        if let (true, StepState::Starting { .. }) = (self.is_agent(t), self.cur()) {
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
        let waiting_held = self.group_waiting_since().map_or(0, |w| (now - w).max(0));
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
        let g = self.group();
        for idx in g {
            let StepState::Running { assignment, since } = self.r.steps[idx].state.clone() else {
                continue;
            };
            let step_wait = secs(&self.r.steps[idx].waiting_since).map_or(0, |w| (now - w).max(0));
            let step = &self.r.pipeline.steps[idx];
            let limit = match (step.timeout, &step.kind) {
                (Some(d), _) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                (None, StepKind::Run { .. }) => RUN_TIMEOUT.as_secs() as i64,
                (None, _) => AGENT_TIMEOUT.as_secs() as i64,
            };
            if secs(&since)
                .is_some_and(|s| now >= s.saturating_add(limit).saturating_add(step_wait))
            {
                self.acts.push(Action::Stop { assignment });
                self.fail_at(idx, &format!("timeout after {} min", limit / 60));
            }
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
