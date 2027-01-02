//! Pipeline steps other nodes sent here (`StepStart`, `StepPoll`, `StepDrop`;
//! `docs/components/fleet.md`, "Pipeline steps on another node"). Each is a one-step run of the
//! project with the same `origin`, in a worktree of its own: the engine of this node starts it,
//! with the profiles, sandbox and keys of this node.
//!
//! What was asked for is in `<home>/steps-received/<token>.json`, which a sandboxed agent cannot
//! reach: it stands in for the user's trust in the pipeline (whoever can send a step here has the
//! account anyway).

use super::report::copy_text;
use super::transport::{
    commit_snapshot, drop_refs, result_ref, sent_ref, HANDOFF, OUTPUT, UNVERIFIED,
};
use super::workers::output_tail;
use super::{read_run, runs_dir, Msg};
use crate::assignments::{git, worktree_base, worktree_cwd};
use crate::manager::Manager;
use crate::moves::{import_branch, package_files, Laps, BUNDLE};
use anyhow::Context;
use protoagent_core::client::moves::local_project_for_remote;
use protoagent_core::pipeline::{self, tree, unverified, Event, Pipeline, Run, RunState};
use protoagent_core::pipeline::{read_spend, StepKind, StepState};
use protoagent_core::store::Store;
use protoagent_protocol::{
    now_rfc3339, HandoffVerdict, MovePackage, MovePlan, RunVerb, StepPackage, StepPhase, StepReport,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};

/// Held while a result is packed: a second poll of the same step would write the same files.
static PACKING: Mutex<()> = Mutex::new(());

/// A step of another node.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Order {
    workdir: PathBuf,
    /// root of the step's worktree
    top: PathBuf,
    /// where its session runs, `Run.worktree`
    worktree: String,
    branch: String,
    /// `HEAD` it started from
    head: String,
    /// the files it started from, as a commit on `head`
    snapshot: String,
    pipeline: Pipeline,
}

impl Order {
    fn path(home: &Path, token: &str) -> PathBuf {
        home.join("steps-received").join(format!("{token}.json"))
    }

    fn load(home: &Path, token: &str) -> Option<Self> {
        // the token comes from a client
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(Self::path(home, token)).ok()?).ok()
    }

    fn run_dir(&self, token: &str) -> PathBuf {
        runs_dir(&self.workdir).join(token)
    }

    /// Deletes the worktree and the branch with whatever is in them.
    fn remove_checkout(&self) {
        let top = self.top.to_string_lossy();
        for args in [
            &["worktree", "remove", "--force", &top][..],
            &["branch", "-q", "-D", &self.branch],
        ] {
            if let Err(e) = git(&self.workdir, args) {
                dwarn!("engine", "step of another node: {e:#}");
            }
        }
    }
}

/// The pipeline of run `run`, when it is a step another node sent into this worktree.
pub(super) fn pipeline_of(home: &Path, run: &str, workdir: &str, wt: &str) -> Option<Pipeline> {
    let order = Order::load(home, run)?;
    (order.workdir == Path::new(workdir) && order.worktree == wt).then_some(order.pipeline)
}

/// Run `run` of this machine is deleted: forgets that it was a step of another node.
pub(super) fn forget(home: &Path, run: &str) {
    if let Some(order) = Order::load(home, run) {
        drop_refs(&order.workdir, run);
        let _ = std::fs::remove_file(Order::path(home, run));
    }
}

fn is_commit(id: &str) -> bool {
    id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Manager {
    pub fn step_start(&self, pkg: StepPackage) -> anyhow::Result<()> {
        let token = pkg.token.clone();
        let package = self.package_dir(&token)?;
        if Order::load(&self.reg.home, &token).is_some() {
            return Ok(()); // sent again: the first answer was lost
        }
        self.refuse_if_halted()?;
        let mut run: Run = serde_json::from_value(pkg.run).context("the step cannot be read")?;
        let one_step = run.steps.len() == 1
            && run.pipeline.steps.len() == 1
            && run.pipeline.steps[0].node.is_none()
            && !matches!(run.pipeline.steps[0].kind, StepKind::Gate { .. });
        anyhow::ensure!(one_step, "expected one agent or run step");
        anyhow::ensure!(
            is_commit(&pkg.head) && is_commit(&pkg.snapshot),
            "bad commit id in the step"
        );
        let workdir = local_project_for_remote(&self.reg.home, &pkg.remote)
            .with_context(|| format!("no project here has the origin {}", pkg.remote))?;
        let workdir = Store::open_in(&self.reg.home, &workdir)?.workdir;
        let run_dir = runs_dir(&workdir).join(&token);
        anyhow::ensure!(!run_dir.exists(), "run \"{token}\" already exists");

        let (base, prefix) = worktree_base(&workdir)?;
        let top = base.join(format!("step-{token}"));
        let order = Order {
            worktree: worktree_cwd(top.clone(), &prefix),
            top,
            branch: format!("pa/step-{token}"),
            head: pkg.head,
            snapshot: pkg.snapshot,
            pipeline: run.pipeline.clone(),
            workdir,
        };
        let started = (|| -> anyhow::Result<()> {
            let source = MovePackage {
                head: order.snapshot.clone(),
                plan: MovePlan {
                    branch: order.branch.clone(),
                    remote: pkg.remote,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut laps = Laps::new();
            import_branch(
                &order.workdir,
                &package,
                &source,
                &sent_ref(&token),
                &order.top,
                &mut laps,
            )?;
            // the result is packed against it
            git(
                &order.workdir,
                &["update-ref", &sent_ref(&token), &order.snapshot],
            )?;
            // the step sees what it would see at home: the same HEAD and uncommitted changes
            git(&order.top, &["reset", "-q", "--mixed", &order.head])?;
            std::fs::create_dir_all(&run_dir)?;
            for e in std::fs::read_dir(package.join("run"))?.flatten() {
                copy_text(&e.path(), &run_dir.join(e.file_name()))?;
            }
            run.id = token.clone();
            run.workdir = order.workdir.to_string_lossy().to_string();
            run.worktree = order.worktree.clone();
            run.branch = order.branch.clone();
            run.created_at = now_rfc3339();
            run.tree = tree::fingerprint(&order.top).unwrap_or_default();
            protoagent_core::paths::atomic_write_durable(
                &Order::path(&self.reg.home, &token),
                &serde_json::to_vec(&order)?,
            )?;
            // the engine does not know this path yet, so it is not a second writer
            let path = run_dir.join("run.json");
            protoagent_core::paths::atomic_write_durable(&path, &serde_json::to_vec_pretty(&run)?)?;
            dinfo!("engine", "step {token} of another node: {laps}");
            self.engine.send(Msg::Event(path, Event::Recover))
        })();
        self.drop_package(&token);
        if started.is_err() {
            if order.top.exists() {
                order.remove_checkout();
            }
            drop_refs(&order.workdir, &token);
            let _ = std::fs::remove_file(Order::path(&self.reg.home, &token));
            let _ = std::fs::remove_dir_all(&run_dir);
        }
        started
    }

    pub fn step_poll(&self, token: &str) -> anyhow::Result<StepReport> {
        let order = Order::load(&self.reg.home, token)
            .with_context(|| format!("step \"{token}\" is not known here"))?;
        let run_dir = order.run_dir(token);
        let run = read_run(&run_dir.join("run.json"))
            .with_context(|| format!("run \"{token}\" of the step cannot be read"))?;
        let step = run.steps.first().context("the run has no step")?;
        let failed = match (&step.state, run.state) {
            (StepState::Done { .. }, _) => None,
            (StepState::Failed { reason, .. }, _) => Some(reason.clone()),
            (_, RunState::Aborted) => Some("aborted on the node".into()),
            (_, RunState::Failed | RunState::Done) => Some(
                run.history
                    .last()
                    .map_or(String::new(), |h| h.detail.clone()),
            ),
            _ => {
                return Ok(StepReport {
                    waiting: !step.waiting_since.is_empty(),
                    cost_usd: step.spend.cost_usd,
                    input: step.spend.input,
                    output: step.spend.output,
                    ..Default::default()
                })
            }
        };
        let _packing = match PACKING.try_lock() {
            Err(TryLockError::WouldBlock) => return Ok(StepReport::default()), // ask again
            r => r.unwrap(),
        };
        let mut report = StepReport {
            phase: match failed {
                None => StepPhase::Done,
                Some(_) => StepPhase::Failed,
            },
            reason: failed.unwrap_or_default(),
            verdict: step.verdict.clone().map(|v| HandoffVerdict {
                ok: v.ok,
                findings: v.findings,
                deliverables: v.deliverables,
            }),
            cost_usd: step.spend.cost_usd,
            input: step.spend.input,
            output: step.spend.output,
            ..Default::default()
        };
        let dir = self.new_package(token)?;
        if let Some(a) = step.state.assignment() {
            // it must not change the files any more, and an agent tells its cost only at its exit
            let _ = self.stop(a);
            if let Some(r) =
                read_spend(&self.reg.home, &run.workdir, a, pipeline::headless(&run, 0))
            {
                (report.cost_usd, report.input, report.output) = (r.cost_usd, r.input, r.output);
            }
            std::fs::write(dir.join(OUTPUT), output_tail(self, a))?;
        }
        let id = &run.pipeline.steps[0].id;
        for (from, to) in [
            (format!("handoff-{id}.md"), HANDOFF),
            (unverified::file_name(id), UNVERIFIED),
        ] {
            let from = run_dir.join(from);
            if from.exists() {
                copy_text(&from, &dir.join(to))?;
            }
        }
        pack_result(&order, token, &dir)?;
        report.files = package_files(&dir)?;
        Ok(report)
    }

    pub fn step_drop(&self, token: &str, discard: bool) -> anyhow::Result<()> {
        // also a package that never became a step
        if self.package_dir(token).is_ok() {
            self.drop_package(token);
        }
        let Some(order) = Order::load(&self.reg.home, token) else {
            return Ok(());
        };
        let workdir = order.workdir.to_string_lossy().to_string();
        if !discard {
            return match self.run_action(&workdir, token, RunVerb::Abort, "") {
                Err(e) if order.run_dir(token).exists() => Err(e),
                _ => Ok(()),
            };
        }
        let run = read_run(&order.run_dir(token).join("run.json"));
        if let Some(a) = run
            .as_ref()
            .and_then(|r| r.steps.first()?.state.assignment())
        {
            let _ = self.stop(a);
        }
        if order.top.exists() {
            order.remove_checkout();
        }
        if run.is_some() {
            self.run_delete(&workdir, token)?;
        }
        forget(&self.reg.home, token);
        Ok(())
    }
}

/// The files and commits of the step as a bundle on top of what it started from; no bundle when it
/// changed nothing.
fn pack_result(order: &Order, token: &str, dir: &Path) -> anyhow::Result<()> {
    let head = git(&order.top, &["rev-parse", "--verify", "HEAD"])?;
    let result = commit_snapshot(&order.top, &head)?;
    let tree_of = |c: &str| {
        git(
            &order.top,
            &["rev-parse", "--verify", &format!("{c}^{{tree}}")],
        )
    };
    if head == order.head && tree_of(&result)? == tree_of(&order.snapshot)? {
        return Ok(());
    }
    let r = result_ref(token);
    git(&order.top, &["update-ref", &r, &result])?;
    let bundle = dir.join(BUNDLE).to_string_lossy().to_string();
    git(
        &order.top,
        &[
            "bundle",
            "create",
            "-q",
            &bundle,
            &r,
            "--not",
            &order.snapshot,
            &order.head,
        ],
    )?;
    Ok(())
}
