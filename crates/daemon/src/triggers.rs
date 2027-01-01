//! Autonomous intake (docs/components/daemon.md, "Triggers"): the `trigger-loop` thread polls
//! the queues named in each project's trusted `.protoagent/triggers.toml`, claims an item and
//! starts a run for it through [`Manager::run_start`], within the limits of that file.
//!
//! What was already started is read back from the project's `run.json` files, so a restart
//! starts nothing twice; only poll times and claims live in memory. The loop is the only owner
//! of that state and holds no daemon lock while it talks to the network.

use crate::manager::{sleep_unless_stopped, Manager};
use crate::pipelines::{over, project_runs};
use anyhow::Context;
use protoagent_core::activity::pricing::PricingTable;
use protoagent_core::pipeline::cron::Schedule;
use protoagent_core::pipeline::triggers::{self, ClaimMode, TriggerKind, TriggerLimits};
use protoagent_core::pipeline::triggers::{TriggerSpec, TriggersConfig};
use protoagent_core::pipeline::{metrics, trust, waves, Run, RunState, StepState};
use protoagent_core::time::{secs, unix_now};
use protoagent_core::{github, linear};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the loop looks for due triggers.
const TICK: Duration = Duration::from_secs(10);
/// Seconds between looks at a cron trigger: its schedule has minutes.
const CRON_INTERVAL: u64 = 60;
/// Seconds an item claimed by someone else is left alone before the claim is tried again.
const DECLINED_TTL: u64 = 3600;
/// A `git push` that takes longer is killed: a stuck remote must not stop all intake.
const PUSH_TIMEOUT: Duration = Duration::from_secs(60);
const DAY: i64 = 86_400;

/// One unit of work: what a run needs to start on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WorkItem {
    /// unique within its trigger: `#12`, `CAN-12`
    pub key: String,
    pub title: String,
    pub body: String,
    /// recorded as the run's ticket; empty for cron
    pub url: String,
    pub labels: Vec<String>,
    /// the branch [`GitBranchClaim`] creates
    pub branch_hint: String,
    /// when true, `body` is passed verbatim as `task.md` (preserving line 1 for wave PR titles)
    pub raw_task: bool,
}

pub(crate) struct PollCtx<'a> {
    pub manager: &'a Manager,
    /// canonical project path
    pub workdir: &'a Path,
    /// existing project runs (used by `local_waves` to gate sequential waves)
    pub runs: &'a [Run],
    /// unix seconds; slots up to `since` were handled (cron)
    pub since: u64,
    pub now: u64,
    /// GitHub's API budget is spent until this time (unix seconds)
    pub github_resume: &'a AtomicU64,
}

/// A queue of work, oldest item first.
pub(crate) trait TriggerSource: Sync {
    fn poll(&self, ctx: &PollCtx<'_>, spec: &TriggerSpec) -> anyhow::Result<Vec<WorkItem>>;
}

/// Makes an item ours before its run starts. `Ok(false)`: somebody else has it.
pub(crate) trait ClaimStrategy: Sync {
    fn claim(&self, workdir: &Path, item: &WorkItem) -> anyhow::Result<bool>;
}

struct GithubIssuesSource;
struct GithubPrsSource;
struct LinearIssuesSource;
struct CronSource;
struct LocalWavesSource;

impl TriggerSource for GithubIssuesSource {
    fn poll(&self, ctx: &PollCtx<'_>, spec: &TriggerSpec) -> anyhow::Result<Vec<WorkItem>> {
        let items = github_queue(ctx, |client, owner, repo| {
            let label = spec.label.as_deref();
            github::list_open_issues(client, owner, repo, label, github::MAX_ITEMS)
        })?;
        Ok((items.into_iter())
            .map(|i| WorkItem {
                key: format!("#{}", i.number),
                title: i.title,
                body: i.body,
                url: i.url,
                labels: i.labels,
                branch_hint: format!("pa/issue-{}", i.number),
                raw_task: false,
            })
            .collect())
    }
}

impl TriggerSource for GithubPrsSource {
    fn poll(&self, ctx: &PollCtx<'_>, spec: &TriggerSpec) -> anyhow::Result<Vec<WorkItem>> {
        let items = github_queue(ctx, |client, owner, repo| {
            let label = spec.label.as_deref();
            github::list_open_prs(client, owner, repo, label, github::MAX_ITEMS)
        })?;
        Ok((items.into_iter())
            .map(|p| WorkItem {
                key: format!("#{}", p.number),
                title: p.title,
                body: p.body,
                url: p.url,
                labels: p.labels,
                // not the PR's own branch: that one exists, so it could never be claimed
                branch_hint: format!("pa/pr-{}", p.number),
                raw_task: false,
            })
            .collect())
    }
}

/// One GitHub query for the project's repository; nothing while the API budget is spent.
fn github_queue<T>(
    ctx: &PollCtx<'_>,
    list: impl FnOnce(&github::Client, &str, &str) -> Result<github::Queue<T>, String>,
) -> anyhow::Result<Vec<T>> {
    if ctx.now < ctx.github_resume.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    let (owner, repo) =
        github::repo_of(ctx.workdir).context("the project has no GitHub `origin` remote")?;
    // a clone: the poller's lock is not held during the request
    let client = github::client(&ctx.manager.github).map_err(|e| anyhow::anyhow!("GitHub: {e}"))?;
    let queue =
        list(&client, &owner, &repo).map_err(|e| anyhow::anyhow!("GitHub {owner}/{repo}: {e}"))?;
    if let Some(t) = queue.pause_until().and_then(secs) {
        ctx.github_resume
            .store(t.try_into().unwrap_or(0), Ordering::Relaxed);
    }
    Ok(queue.items)
}

impl TriggerSource for LinearIssuesSource {
    fn poll(&self, ctx: &PollCtx<'_>, spec: &TriggerSpec) -> anyhow::Result<Vec<WorkItem>> {
        let dir = ctx.workdir.to_string_lossy();
        // read from the project's file: no lock is involved
        let key = linear::project_key(&dir)
            .with_context(|| format!("no {} in {dir}/{}", linear::KEY_VAR, linear::ENV_FILE))?;
        let team = spec.team.as_deref().unwrap_or_default();
        let state = spec.state.as_deref().unwrap_or_default();
        let items =
            linear::list_issues_by_state(&key, team, state, 100).map_err(anyhow::Error::msg)?;
        Ok((items.into_iter())
            .map(|i| WorkItem {
                branch_hint: format!("pa/issue-{}", i.identifier),
                key: i.identifier,
                title: i.title,
                body: i.body,
                url: i.url,
                labels: i.labels,
                raw_task: false,
            })
            .collect())
    }
}

impl TriggerSource for CronSource {
    /// The last slot that passed since the previous poll, if any.
    fn poll(&self, ctx: &PollCtx<'_>, spec: &TriggerSpec) -> anyhow::Result<Vec<WorkItem>> {
        let text = spec.schedule.as_deref().unwrap_or_default();
        let schedule = Schedule::parse(text).map_err(anyhow::Error::msg)?;
        Ok((schedule.latest(ctx.since, ctx.now).into_iter())
            .map(|slot| WorkItem {
                key: format!("{}-{slot}", spec.id),
                title: format!("scheduled run (`{text}` UTC)"),
                branch_hint: format!("pa/cron-{}-{slot}", spec.id),
                ..WorkItem::default()
            })
            .collect())
    }
}

impl TriggerSource for LocalWavesSource {
    fn poll(&self, ctx: &PollCtx<'_>, spec: &TriggerSpec) -> anyhow::Result<Vec<WorkItem>> {
        let rel_dir = spec.dir.as_deref().unwrap_or(waves::DEFAULT_DIR);
        let (packs, warnings) = waves::load_queue(ctx.workdir, rel_dir);
        for w in warnings {
            dwarn!("triggers", "{}: {w}", ctx.workdir.display());
        }
        if packs.is_empty() {
            return Ok(Vec::new());
        }
        let Some(base_canon) = waves::resolve_waves_dir(ctx.workdir, rel_dir)? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for pack in packs {
            let Some((wave_num, path)) = waves::next_ready_wave(&pack, ctx.runs) else {
                continue;
            };
            let body = match waves::read_bounded_string(&path, &base_canon, waves::MAX_TASK_BYTES) {
                Ok(text) => text,
                Err(e) => {
                    dwarn!(
                        "triggers",
                        "{}: pack `{}` wave-{wave_num}: {e:#}",
                        ctx.workdir.display(),
                        pack.slug
                    );
                    continue;
                }
            };
            out.push(WorkItem {
                key: format!("{}/wave-{wave_num}", pack.slug),
                title: waves::first_line_title(&body),
                body,
                url: waves::ticket_for(&pack.slug, wave_num),
                labels: pack.entry.labels,
                branch_hint: format!("pa/wave-{}-{wave_num}", pack.slug),
                raw_task: true,
            });
        }
        Ok(out)
    }
}

fn source_for(kind: TriggerKind) -> &'static dyn TriggerSource {
    match kind {
        TriggerKind::GithubIssues => &GithubIssuesSource,
        TriggerKind::GithubPrs => &GithubPrsSource,
        TriggerKind::LinearIssues => &LinearIssuesSource,
        TriggerKind::Cron => &CronSource,
        TriggerKind::LocalWaves => &LocalWavesSource,
    }
}

struct NoClaim;

impl ClaimStrategy for NoClaim {
    fn claim(&self, _workdir: &Path, _item: &WorkItem) -> anyhow::Result<bool> {
        Ok(true)
    }
}

/// Claims by creating the item's branch on `origin`: the one push that creates it wins.
struct GitBranchClaim;

impl ClaimStrategy for GitBranchClaim {
    fn claim(&self, workdir: &Path, item: &WorkItem) -> anyhow::Result<bool> {
        let base = remote_base(workdir)?;
        let dst = format!("refs/heads/{}", item.branch_hint);
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(workdir)
            // the claim pushes no new commit: the project's pre-push hook has nothing to check
            .args(["push", "--porcelain", "--no-verify"])
            // whatever the user's git config says, only the claim branch is pushed
            .args(["--no-follow-tags", "--recurse-submodules=no"])
            // an empty lease means "the branch must not exist". A plain push would also succeed
            // for a second claimer, as "up to date" or as a fast-forward
            .arg(format!("--force-with-lease={dst}:"))
            .arg("origin")
            .arg(format!("{base}:{dst}"))
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "");
        let (stdout, stderr) = output_within(&mut cmd, PUSH_TIMEOUT).context("git push")?;
        // `<flag>\t<from>:<to>\t<summary>`: `*` a new ref, `=` up to date, `!` rejected
        let line = (stdout.lines())
            .find(|l| l.split('\t').nth(1).is_some_and(|r| r.ends_with(&dst)))
            .unwrap_or_default();
        let conflict = ["[rejected]", "already exists", "cannot lock ref"];
        match line.chars().next() {
            Some('*') => Ok(true),
            Some('=') => Ok(false),
            Some('!') if conflict.iter().any(|c| line.contains(c)) => Ok(false),
            _ => anyhow::bail!("claim {}: {} {}", item.branch_hint, line, stderr.trim()),
        }
    }
}

/// A commit `origin` already has, so a claim never publishes local work.
fn remote_base(workdir: &Path) -> anyhow::Result<String> {
    ["origin/HEAD", "origin/main", "origin/master"]
        .iter()
        .find_map(|r| {
            let commit = format!("{r}^{{commit}}");
            crate::assignments::git(workdir, &["rev-parse", "--verify", "--quiet", &commit]).ok()
        })
        .context("no default branch of `origin`; run `git remote set-head origin -a`")
}

/// (stdout, stderr) of `cmd`, whatever its exit status; an error if it runs longer than `limit`,
/// after which neither it nor its children run.
fn output_within(cmd: &mut Command, limit: Duration) -> std::io::Result<(String, String)> {
    use nix::sys::signal::{killpg, Signal};
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    fn drain(pipe: Option<impl Read + std::os::fd::AsRawFd>) -> String {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            // git has exited, but an ssh master it left behind may hold the pipe open: take
            // what is there and do not wait for the end of file
            if crate::pty::set_nonblocking(&p).is_ok() {
                let _ = p.read_to_end(&mut buf);
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    protoagent_sys::spawn_own(cmd, |mut child| {
        let deadline = Instant::now() + limit;
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                // the group: git's transport helper outlives git and could still push. The
                // child is not waited for yet, so its pid still names the group
                let _ = killpg(
                    nix::unistd::Pid::from_raw(child.id() as i32),
                    Signal::SIGKILL,
                );
                child.wait()?;
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok((drain(child.stdout.take()), drain(child.stderr.take())))
    })
}

fn claim_for(mode: ClaimMode) -> &'static dyn ClaimStrategy {
    match mode {
        ClaimMode::None => &NoClaim,
        ClaimMode::Branch => &GitBranchClaim,
    }
}

/// Starts the `trigger-loop` thread; it ends on shutdown.
pub(crate) fn spawn(m: Arc<Manager>) {
    std::thread::Builder::new()
        .name("trigger-loop".into())
        .spawn(move || {
            let source = |kind| source_for(kind);
            let claim = |mode| claim_for(mode);
            let mut intake = Intake::new(&m, &source, &claim);
            loop {
                intake.tick(unix_now());
                if sleep_unless_stopped(TICK, &mut || m.shutdown.load(Ordering::SeqCst)) {
                    return;
                }
            }
        })
        .expect("spawn trigger-loop thread");
}

/// What the loop remembers of one trigger between polls.
struct TriggerState {
    polled_at: Option<u64>,
    /// cron slots up to this time are done; a new trigger starts with the next one
    since: u64,
    /// claimed, but the run did not start: not claimed again
    claimed: HashSet<String>,
    /// claimed by somebody else → when we learned it
    declined: HashMap<String, u64>,
}

struct Intake<'a> {
    m: &'a Manager,
    source: &'a dyn Fn(TriggerKind) -> &'a dyn TriggerSource,
    claim: &'a dyn Fn(ClaimMode) -> &'a dyn ClaimStrategy,
    /// (project, trigger id) → state; projects are bounded by the recents list
    states: HashMap<(PathBuf, String), TriggerState>,
    /// (project, trigger id or "") → why it is not starting runs, logged when it changes
    notes: HashMap<(PathBuf, String), String>,
    github_resume: AtomicU64,
}

impl<'a> Intake<'a> {
    fn new(
        m: &'a Manager,
        source: &'a dyn Fn(TriggerKind) -> &'a dyn TriggerSource,
        claim: &'a dyn Fn(ClaimMode) -> &'a dyn ClaimStrategy,
    ) -> Self {
        Self {
            m,
            source,
            claim,
            states: HashMap::new(),
            notes: HashMap::new(),
            github_resume: AtomicU64::new(0),
        }
    }

    /// One pass over the recent projects.
    fn tick(&mut self, now: u64) {
        let mut projects: Vec<PathBuf> = Vec::new();
        for p in protoagent_core::store::recent_load(&self.m.reg.home).projects {
            // the canonical path keys the trust record
            match std::fs::canonicalize(&p.path) {
                Ok(wd) if !projects.contains(&wd) => projects.push(wd),
                _ => {}
            }
        }
        self.states.retain(|(wd, _), _| projects.contains(wd));
        self.notes.retain(|(wd, _), _| projects.contains(wd));
        for wd in &projects {
            if !self.paused(wd) {
                self.project(wd, now);
            }
        }
    }

    /// The human stopped intake, or the daemon is stopping.
    fn paused(&self, wd: &Path) -> bool {
        self.m.shutdown.load(Ordering::SeqCst)
            || protoagent_core::paths::halted_file(&self.m.reg.home).exists()
            || wd.join(".protoagent/PAUSE").exists()
    }

    fn project(&mut self, wd: &Path, now: u64) {
        if !triggers::file(wd).exists() {
            return;
        }
        let cfg = self.trusted_config(wd);
        let note = cfg.as_ref().err().map(|e| format!("{e:#}"));
        self.note(wd, "", note);
        let Ok(cfg) = cfg else { return };
        for spec in &cfg.triggers {
            let interval = spec.interval.map_or(CRON_INTERVAL, |d| d.as_secs());
            let key = (wd.to_path_buf(), spec.id.clone());
            // out of the map while in use: the trigger's pass borrows the rest of `self`
            let mut st = self.states.remove(&key).unwrap_or(TriggerState {
                polled_at: None,
                since: now,
                claimed: HashSet::new(),
                declined: HashMap::new(),
            });
            // `t > now`: the clock was set back
            if (st.polled_at).is_none_or(|t| now >= t + interval || t > now) {
                st.polled_at = Some(now);
                let note = self.trigger(wd, &cfg.limits, spec, &mut st, now).err();
                self.note(wd, &spec.id, note.map(|e| format!("{e:#}")));
            }
            self.states.insert(key, st);
        }
    }

    /// The parsed file, from the very text the human confirmed.
    fn trusted_config(&self, wd: &Path) -> anyhow::Result<TriggersConfig> {
        let snap = trust::snapshot_triggers(wd)?;
        anyhow::ensure!(
            trust::triggers_trusted(&self.m.reg.home, &snap),
            "triggers.toml is not trusted; confirm it with `protoagent triggers trust`"
        );
        Ok(triggers::parse(&snap.toml)?)
    }

    /// Polls one due trigger and starts what the limits allow. An error says why it stopped
    /// before the end of the queue.
    fn trigger(
        &self,
        wd: &Path,
        limits: &TriggerLimits,
        spec: &TriggerSpec,
        st: &mut TriggerState,
        now: u64,
    ) -> anyhow::Result<()> {
        let mut runs = project_runs(wd);
        self.check_limits(limits, spec, &runs, now)?;
        let ctx = PollCtx {
            manager: self.m,
            workdir: wd,
            runs: &runs,
            since: st.since,
            now,
            github_resume: &self.github_resume,
        };
        let items = (self.source)(spec.source).poll(&ctx, spec)?;
        st.declined.retain(|_, at| now < *at + DECLINED_TTL);
        // one bad pipeline does not stop items routed to another
        let mut skipped = None;
        for item in &items {
            let wanted = spec.source == TriggerKind::Cron
                || (spec.label.as_ref()).is_none_or(|l| item.labels.contains(l));
            if !wanted || started(&runs, spec, item) || st.declined.contains_key(&item.key) {
                continue;
            }
            if self.paused(wd) {
                return Ok(());
            }
            self.check_limits(limits, spec, &runs, now)?;
            let pipeline = route(spec, item);
            // before the claim: an item claimed for a run that cannot start is lost to others
            if let Err(e) = self.m.pipeline_ready(wd, pipeline) {
                skipped = Some(e.context(format!("item {}", item.key)));
                continue;
            }
            if !st.claimed.contains(&item.key) {
                if !(self.claim)(spec.claim).claim(wd, item)? {
                    st.declined.insert(item.key.clone(), now);
                    continue;
                }
                st.claimed.insert(item.key.clone());
            }
            let task = task_text(item);
            let wds = wd.to_string_lossy();
            let run = (self.m).run_start(&wds, pipeline, &task, false, true, &item.url)?;
            st.claimed.remove(&item.key);
            let run: Run = serde_json::from_value(run)?;
            dinfo!(
                "triggers",
                "{wds}: trigger {} started run {} ({pipeline}) for {}",
                spec.id,
                run.id,
                item.key
            );
            runs.push(run);
        }
        match skipped {
            Some(e) => Err(e),
            None => {
                st.since = now;
                Ok(())
            }
        }
    }

    /// An error names the limit that keeps the trigger from starting another run.
    fn check_limits(
        &self,
        limits: &TriggerLimits,
        spec: &TriggerSpec,
        runs: &[Run],
        now: u64,
    ) -> anyhow::Result<()> {
        let failures = consecutive_failures(runs);
        anyhow::ensure!(
            failures < limits.max_consecutive_failures as usize,
            "stopped after {failures} failed runs in a row; replay or delete them to go on"
        );
        let active = || runs.iter().filter(|r| !over(r));
        let n = active().count();
        anyhow::ensure!(
            n < limits.max_concurrent_runs,
            "waiting: {n} unfinished runs, max_concurrent_runs is {}",
            limits.max_concurrent_runs
        );
        if spec.serial {
            // by pipeline, so a run the human started by hand counts too
            let busy = active().find(|r| spec.pipelines().any(|p| p == r.pipeline.name));
            if let Some(r) = busy {
                anyhow::bail!("waiting: serial, run {} is not finished", r.id);
            }
        }
        if let Some(max) = limits.daily_max_micro_usd {
            let spent = self.spent_today(runs, now);
            anyhow::ensure!(
                spent < max,
                "daily_max_usd reached: ${:.2} of ${:.2} spent today (UTC)",
                spent as f64 / 1e6,
                max as f64 / 1e6
            );
        }
        Ok(())
    }

    /// Micro-USD spent by the runs that did anything on the UTC day of `now`. `run.json` has no
    /// cost per day, so a run that began earlier counts in full: too much rather than too little.
    fn spent_today(&self, runs: &[Run], now: u64) -> u64 {
        let midnight = now as i64 / DAY * DAY;
        let (table, _) = PricingTable::load(&self.m.reg.home);
        let today: Vec<Run> = (runs.iter())
            .filter(|r| r.state == RunState::Running || last_activity(r) >= midnight)
            .cloned()
            .map(|mut r| {
                // a step that reports tokens but no cost is priced by its model, if it names one
                for (step, st) in r.pipeline.steps.iter().zip(&mut r.steps) {
                    if let (Some(model), true) = (&step.model, st.spend.cost_usd == 0.0) {
                        let (input, output) = (st.spend.input, st.spend.output);
                        st.spend.cost_usd = table.estimate_usd(model, input, 0, output);
                    }
                }
                r
            })
            .collect();
        metrics::aggregate(&today).total_micro_usd
    }

    /// Logs why a project or trigger starts nothing, once per change.
    fn note(&mut self, wd: &Path, id: &str, note: Option<String>) {
        let key = (wd.to_path_buf(), id.to_string());
        let Some(note) = note else {
            self.notes.remove(&key);
            return;
        };
        if self.notes.get(&key) != Some(&note) {
            dwarn!("triggers", "{} {id}: {note}", wd.display());
            self.notes.insert(key, note);
        }
    }
}

/// The pipeline of the item's first label that has a route, else the trigger's own.
fn route<'s>(spec: &'s TriggerSpec, item: &WorkItem) -> &'s str {
    (item.labels.iter())
        .find_map(|l| spec.route_by_label.get(l))
        .unwrap_or(&spec.pipeline)
}

/// A run of this trigger's pipelines, in any state, already has the item as its ticket.
fn started(runs: &[Run], spec: &TriggerSpec, item: &WorkItem) -> bool {
    let url = item.url.trim();
    !url.is_empty()
        && (runs.iter()).any(|r| r.ticket == url && spec.pipelines().any(|p| p == r.pipeline.name))
}

/// The key comes first: `steps/pr-checkout.sh` takes the first number as the PR's.
/// For `local_waves`, `raw_task` preserves the wave file verbatim so line 1 stays the PR title.
fn task_text(item: &WorkItem) -> String {
    if item.raw_task {
        return item.body.clone();
    }
    let mut s = format!("{} {}\n", item.key, item.title);
    for part in [&item.url, &item.body] {
        if !part.is_empty() {
            s += &format!("\n{part}\n");
        }
    }
    s
}

/// Unix seconds of the run's last history entry, or of its start.
fn last_activity(r: &Run) -> i64 {
    let at = r.history.last().map_or(&r.created_at, |h| &h.at);
    secs(at).unwrap_or(0)
}

/// How many of the project's last settled runs failed in a row. A run paused on a failed step
/// is a failure too; an aborted run says nothing.
fn consecutive_failures(runs: &[Run]) -> usize {
    let failed = |r: &Run| match r.state {
        RunState::Failed => Some(true),
        RunState::Done => Some(false),
        RunState::Paused => (r.steps.iter())
            .any(|s| matches!(s.state, StepState::Failed { .. }))
            .then_some(true),
        RunState::Running | RunState::Aborted => None,
    };
    let mut settled: Vec<(i64, bool)> = (runs.iter())
        .filter_map(|r| Some((last_activity(r), failed(r)?)))
        .collect();
    settled.sort_by_key(|(at, _)| *at);
    settled.iter().rev().take_while(|(_, f)| *f).count()
}

#[cfg(test)]
mod tests;
