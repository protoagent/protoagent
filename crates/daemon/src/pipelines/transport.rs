//! Where a pipeline step runs: on this machine ([`LocalTransport`]) or, for a step with `node`, on
//! another node of the fleet ([`FleetBundleTransport`]; `docs/components/fleet.md`, "Pipeline
//! steps on another node"). This module is the asking side; [`super::received`] is the node's.
//!
//! A step on a node has the assignment id `<node>:<token>`, so the engine finds it again after a
//! restart. What was sent is remembered in `<home>/steps-sent/<token>.json`.

use super::report::{copy_text, open_text};
use super::workers::CreateStepJob;
use crate::assignments::git;
use crate::holdout::Holdout;
use crate::manager::Manager;
use crate::moves::{package_files, BUNDLE};
use anyhow::Context;
use protoagent_core::client::moves::{download, upload, without_credentials};
use protoagent_core::client::nodes::local_sock;
use protoagent_core::pipeline::{tree, unverified, Pipeline, Reading};
use protoagent_core::store::new_id;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{DaemonError, MoveFile, StepPackage, StepPhase, StepReport};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The local end of a tunnel accepts even when the node behind it is gone.
const CONNECT: Duration = Duration::from_secs(10);
/// One answer of the node. Long: it may fetch `origin`, or stop a session and pack its result.
const ANSWER: Duration = Duration::from_secs(300);
/// Limit of all files of a result.
const MAX_RESULT: u64 = 512 << 20;

/// The texts of a result, next to [`BUNDLE`].
pub(super) const HANDOFF: &str = "handoff.md";
pub(super) const UNVERIFIED: &str = "unverified.txt";
pub(super) const OUTPUT: &str = "output.txt";

/// Starts and stops the session of a step.
pub(super) trait StepTransport: Sync {
    /// Creates the step of `job`, whose confirmed pipeline is `pipeline`; answers its assignment id.
    fn create(
        &self,
        m: &Manager,
        job: CreateStepJob,
        pipeline: &Pipeline,
    ) -> anyhow::Result<String>;
    /// Starts the session of a created step, or resumes it.
    fn open(&self, m: &Manager, workdir: &str, assignment: &str) -> anyhow::Result<()>;
    fn stop(&self, m: &Manager, assignment: &str) -> anyhow::Result<()>;
}

/// The transport of a step with this `node`.
pub(super) fn for_step(node: Option<&str>) -> &'static dyn StepTransport {
    match node {
        None => &LocalTransport,
        Some(_) => &FleetBundleTransport,
    }
}

/// The transport that created `assignment`.
pub(super) fn for_assignment(assignment: &str) -> &'static dyn StepTransport {
    for_step(on_node(assignment).map(|(node, _)| node))
}

/// `<node>:<token>` of a step on another node; None for an assignment of this machine, whose id
/// has no `:`.
pub(super) fn on_node(assignment: &str) -> Option<(&str, &str)> {
    assignment.split_once(':')
}

/// The ref that keeps commit `snapshot` of step `token`, on both nodes.
pub(super) fn sent_ref(token: &str) -> String {
    format!("refs/protoagent/steps/{token}")
}

/// The ref of the result of step `token`.
pub(super) fn result_ref(token: &str) -> String {
    format!("refs/protoagent/steps/{token}-result")
}

pub(super) fn drop_refs(repo: &Path, token: &str) {
    for r in [sent_ref(token), result_ref(token)] {
        let _ = git(repo, &["update-ref", "-d", &r]);
    }
}

/// Commits the files of the checkout at `top` on top of `head`, without touching its index,
/// branch or files. The secrets of this machine stay out ([`tree::snapshot`]).
pub(super) fn commit_snapshot(top: &Path, head: &str) -> anyhow::Result<String> {
    let tree = tree::snapshot(top)?;
    git(
        top,
        &[
            "-c",
            "user.name=protoagent",
            "-c",
            "user.email=protoagent@localhost",
            "commit-tree",
            &tree,
            "-p",
            head,
            "-m",
            "protoagent: pipeline step",
        ],
    )
}

/// A session of this daemon.
struct LocalTransport;

impl StepTransport for LocalTransport {
    fn create(
        &self,
        m: &Manager,
        job: CreateStepJob,
        pipeline: &Pipeline,
    ) -> anyhow::Result<String> {
        let CreateStepJob {
            step_id,
            workdir,
            run_id,
            worktree,
            branch,
            sandbox,
            active_agent,
            active_model,
            exclude_assignments,
            mut spec,
            ..
        } = job;
        // from the confirmed text, not from `run.json`, which an agent can write
        let holdout = Holdout::new(pipeline, &step_id, Path::new(&workdir), &worktree)?;
        let store = protoagent_core::store::Store::open_in(&m.reg.home, &workdir)?;
        if let Some(existing) = store.list()?.into_iter().find(|a| {
            a.run == run_id
                && a.agent == spec.agent
                && !exclude_assignments.iter().any(|x| x == &a.id)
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
        if spec.agent != "sh" {
            if let Some(step_cfg) = pipeline.steps.iter().find(|s| s.id == step_id) {
                if let Ok(profile) = m.resolve_profile(&workdir, &spec.agent) {
                    if active_model.is_some() {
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
                    let mut step_for_intent = step_cfg.clone();
                    step_for_intent.model = active_model.clone().or_else(|| {
                        active_agent
                            .is_none()
                            .then(|| step_cfg.model.clone())
                            .flatten()
                    });
                    let (model, effort) = protoagent_core::pipeline::resolve_step_intent(
                        &profile,
                        &step_for_intent,
                        &spec.args,
                    );
                    let kind = protoagent_core::agent::for_profile(&profile);
                    let use_driver = spec.headless
                        && match profile.acp.as_ref() {
                            Some(c) => {
                                c.transport
                                    != protoagent_protocol::agent::HeadlessTransport::StreamJson
                            }
                            None => kind.config_client_name() == "acp",
                        };
                    if let Some(model) = model {
                        if use_driver {
                            spec.args.extend(["--model".into(), model]);
                        } else {
                            spec.args.extend(
                                protoagent_core::backend::backend(kind)
                                    .cli()
                                    .model_args(&model),
                            );
                        }
                    }
                    if let Some(effort) = effort {
                        if use_driver {
                            spec.args.extend(["--effort".into(), effort]);
                        } else {
                            match kind.caps().effort_arg {
                                Some(protoagent_protocol::agent::EffortArg::Flag(flag)) => {
                                    spec.args.extend([flag.into(), effort]);
                                }
                                Some(protoagent_protocol::agent::EffortArg::ConfigPrefix(
                                    flag,
                                    prefix,
                                )) => {
                                    spec.args.extend([flag.into(), format!("{prefix}{effort}")]);
                                }
                                None => {}
                            }
                        }
                    }
                }
            }
        }
        let a = m.assignment_new_step(
            &workdir, spec, &run_id, &step_id, &worktree, &branch, sandbox,
        )?;
        if let Some(h) = &holdout {
            h.save(&m.reg.home, &a.id)?;
        }
        Ok(a.id)
    }

    fn open(&self, m: &Manager, workdir: &str, assignment: &str) -> anyhow::Result<()> {
        m.assignment_open(workdir, assignment).map(drop)
    }

    fn stop(&self, m: &Manager, assignment: &str) -> anyhow::Result<()> {
        m.stop(assignment)
    }
}

/// A one-step run on another node, over the tunnel socket `<home>/nodes/<node>.sock` that a client
/// keeps up. The code goes there and back as git bundles.
struct FleetBundleTransport;

/// It did not work this time and may the next: the node is away, or git could not finish here.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct NotNow(String);

/// What went to the node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Sent {
    /// root of the checkout the run works in
    top: PathBuf,
    /// its `HEAD`
    head: String,
    /// its files, as a commit on `head`
    snapshot: String,
    /// the result is in the checkout: a second poll must not apply it again
    applied: bool,
    /// saved before the first file is changed
    #[serde(default)]
    plan: Option<Plan>,
}

/// How a result changes the files of the checkout, as git trees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Plan {
    /// before
    from: String,
    /// after
    to: String,
}

impl Sent {
    fn path(home: &Path, token: &str) -> PathBuf {
        home.join("steps-sent").join(format!("{token}.json"))
    }

    fn load(home: &Path, token: &str) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(Self::path(home, token)).ok()?).ok()
    }

    fn save(&self, home: &Path, token: &str) -> anyhow::Result<()> {
        protoagent_core::paths::atomic_write(&Self::path(home, token), &serde_json::to_vec(self)?)
    }

    fn forget(&self, home: &Path, token: &str) {
        drop_refs(&self.top, token);
        let _ = std::fs::remove_file(Self::path(home, token));
    }
}

fn connect(m: &Manager, node: &str) -> anyhow::Result<Connection> {
    let conn = Connection::connect_to_within(&local_sock(&m.reg.home, node), CONNECT);
    let conn = conn.map_err(|e| {
        dwarn!("engine", "node {node}: {e:#}");
        if e.chain().any(|c| c.is::<std::io::Error>()) {
            NotNow(format!("node `{node}` tunnel is not connected")).into()
        } else {
            e.context(format!("node `{node}`"))
        }
    })?;
    conn.set_io_timeout(Some(ANSWER))
        .map_err(|e| lost(node, e))?;
    Ok(conn)
}

/// The error of a call to `node`: an answer of its daemon is final, anything else is the link.
fn lost(node: &str, e: anyhow::Error) -> anyhow::Error {
    if e.chain().any(|c| c.is::<std::io::Error>()) && !e.chain().any(|c| c.is::<DaemonError>())
        || protoagent_protocol::client::is_connection_closed(&e)
    {
        NotNow(format!("node `{node}`: connection lost: {e:#}")).into()
    } else {
        e.context(format!("node `{node}`"))
    }
}

impl StepTransport for FleetBundleTransport {
    fn create(
        &self,
        m: &Manager,
        job: CreateStepJob,
        _pipeline: &Pipeline,
    ) -> anyhow::Result<String> {
        let (node, run) = job.remote.context("the step has no node")?;
        let run = run.context("the step has nothing to send to its node")?;
        // before anything is packed: most failures are here
        let mut conn = connect(m, &node)?;
        conn.step_support().map_err(|e| lost(&node, e))?;

        let run_dir = super::runs_dir(Path::new(&job.workdir)).join(&job.run_id);
        let checkout = if job.worktree.is_empty() {
            &job.workdir
        } else {
            &job.worktree
        };
        let top = PathBuf::from(git(Path::new(checkout), &["rev-parse", "--show-toplevel"])?);
        let remote = git(&top, &["remote", "get-url", "origin"]).map_err(|_| {
            anyhow::anyhow!("node `{node}` finds the project by its `origin`, and it has none here")
        })?;
        let head = git(&top, &["rev-parse", "--verify", "HEAD"])?;
        let sent = Sent {
            snapshot: commit_snapshot(&top, &head)?,
            head,
            top,
            applied: false,
            plan: None,
        };
        let token = new_id();
        let assignment = format!("{node}:{token}");
        let dir = m.new_package(&token)?;
        let started = (|| -> anyhow::Result<()> {
            pack(&sent, &token, &dir)?;
            copy_inputs(&run_dir, &dir.join("run"))?;
            sent.save(&m.reg.home, &token)?;
            let files = package_files(&dir)?;
            upload(&mut conn, &token, &dir, &files, &node).map_err(|e| lost(&node, e))?;
            let package = StepPackage {
                token: token.clone(),
                remote: without_credentials(&remote),
                head: sent.head.clone(),
                snapshot: sent.snapshot.clone(),
                run: serde_json::to_value(&run)?,
            };
            conn.step_start(package).map_err(|e| lost(&node, e))
        })();
        m.drop_package(&token);
        if let Err(e) = started {
            // it may have started all the same, when only the answer was lost
            if let Err(why) = connect(m, &node).and_then(|mut c| c.step_drop(&token, true)) {
                dwarn!("engine", "step {assignment} may be left there: {why:#}");
            }
            sent.forget(&m.reg.home, &token);
            return Err(e);
        }
        dinfo!(
            "engine",
            "run {} step {} is {assignment}",
            job.run_id,
            job.step_id
        );
        Ok(assignment)
    }

    /// The node started it in `create`, and brings it up again itself.
    fn open(&self, _m: &Manager, _workdir: &str, _assignment: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Ends the step on its node. One whose result is here leaves nothing there; any other is
    /// aborted and keeps its worktree on the node, because its work is nowhere else.
    fn stop(&self, m: &Manager, assignment: &str) -> anyhow::Result<()> {
        let Some((node, token)) = on_node(assignment) else {
            return Ok(());
        };
        let Some(sent) = Sent::load(&m.reg.home, token) else {
            return Ok(()); // stopped before
        };
        connect(m, node)?
            .step_drop(token, sent.applied)
            .map_err(|e| lost(node, e))?;
        sent.forget(&m.reg.home, token);
        Ok(())
    }
}

/// The local traces of a step whose run is deleted, also when its node could not be told.
pub(super) fn forget(m: &Manager, assignment: &str) {
    if let Some((_, token)) = on_node(assignment) {
        if let Some(sent) = Sent::load(&m.reg.home, token) {
            sent.forget(&m.reg.home, token);
        }
    }
}

/// The checkout as a bundle on top of what `origin` has.
fn pack(sent: &Sent, token: &str, dir: &Path) -> anyhow::Result<()> {
    let r = sent_ref(token);
    git(&sent.top, &["update-ref", &r, &sent.snapshot])?;
    let bundle = dir.join(BUNDLE).to_string_lossy().to_string();
    let args = ["bundle", "create", "-q", &bundle, &r];
    git(
        &sent.top,
        &[&args[..], &["--not", "--remotes=origin"]].concat(),
    )?;
    Ok(())
}

/// The texts of the run directory a prompt may name: the task, handoffs, feedback and outputs.
fn copy_inputs(run_dir: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(run_dir)?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let text = name == "task.md"
            || (name.ends_with(".md")
                && (name.starts_with("handoff-")
                    || name.starts_with("portable-handoff-")
                    || name.starts_with("context-")
                    || name.starts_with("feedback-")))
            || (name.starts_with("output-") && name.ends_with(".txt"));
        if text {
            copy_text(&e.path(), &to.join(&name))?;
        }
    }
    Ok(())
}

/// How a step on a node ended.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Ended {
    /// why it failed; None: it is done
    pub(super) failed: Option<String>,
    pub(super) verdict: Option<protoagent_core::pipeline::verdict::Verdict>,
}

/// What a look at a step on a node gave.
#[derive(Debug)]
pub(super) enum Polled {
    Working {
        waiting: bool,
        spent: Reading,
    },
    /// the node does not answer and the step may still work, or its result could not be put in
    /// place this time
    Lost(String),
    /// its changes, handoff, report and output are here
    Ended {
        how: Ended,
        spent: Reading,
    },
    /// it cannot end well: the node does not know it, or its changes do not apply
    Broken(String),
}

/// Asks the node how `assignment`, step `step_id` of the run at `run_dir`, is doing, and brings
/// its result here once it ended.
pub(super) fn poll(m: &Manager, assignment: &str, run_dir: &Path, step_id: &str) -> Polled {
    match try_poll(m, assignment, run_dir, step_id) {
        Ok(p) => p,
        Err(e) if e.is::<NotNow>() => Polled::Lost(e.to_string()),
        Err(e) => Polled::Broken(format!("{e:#}")),
    }
}

fn try_poll(
    m: &Manager,
    assignment: &str,
    run_dir: &Path,
    step_id: &str,
) -> anyhow::Result<Polled> {
    let (node, token) = on_node(assignment).context("not a step of another node")?;
    let mut sent = Sent::load(&m.reg.home, token)
        .with_context(|| format!("no record of what was sent to node `{node}`"))?;
    let mut conn = connect(m, node)?;
    let report = conn.step_poll(token).map_err(|e| lost(node, e))?;
    let spent = Reading {
        cost_usd: report.cost_usd,
        input: report.input,
        output: report.output,
    };
    if report.phase == StepPhase::Working {
        return Ok(Polled::Working {
            waiting: report.waiting,
            spent,
        });
    }
    check_files(node, &report.files)?;
    let dir = m.new_package(token)?;
    let brought = (|| -> anyhow::Result<()> {
        download(&mut conn, token, &report.files, &dir, node).map_err(|e| lost(node, e))?;
        if !sent.applied {
            if dir.join(BUNDLE).exists() {
                apply(&m.reg.home, &mut sent, token, &dir).map_err(|e| {
                    match e.downcast_ref::<NotNow>() {
                        Some(why) => NotNow(format!("node `{node}`: {why}")).into(),
                        None => e.context(format!("node `{node}`")),
                    }
                })?;
            }
            sent.applied = true;
            sent.save(&m.reg.home, token)?;
        }
        for (from, to) in [
            (HANDOFF, format!("handoff-{step_id}.md")),
            (UNVERIFIED, unverified::file_name(step_id)),
            (OUTPUT, output_name(step_id)),
        ] {
            let to = run_dir.join(to);
            // nothing of an earlier pass may stand for this one
            let _ = std::fs::remove_file(&to);
            if dir.join(from).exists() {
                copy_text(&dir.join(from), &to)?;
            }
        }
        Ok(())
    })();
    m.drop_package(token);
    brought?;
    Ok(Polled::Ended {
        how: ended(report),
        spent,
    })
}

fn ended(report: StepReport) -> Ended {
    Ended {
        failed: (report.phase == StepPhase::Failed).then_some(report.reason),
        verdict: report
            .verdict
            .map(|v| protoagent_core::pipeline::verdict::Verdict {
                ok: v.ok,
                findings: v.findings,
                deliverables: v.deliverables,
            }),
    }
}

/// The last lines a step on a node printed, in the run directory.
fn output_name(step_id: &str) -> String {
    format!("output-{step_id}.txt")
}

/// The saved output of step `step_id`, for the feedback of its failure.
pub(super) fn saved_output(run_dir: &Path, step_id: &str) -> String {
    open_text(&run_dir.join(output_name(step_id))).unwrap_or_default()
}

/// The names and sizes come from the node and become files here.
fn check_files(node: &str, files: &[MoveFile]) -> anyhow::Result<()> {
    let known = [BUNDLE, HANDOFF, UNVERIFIED, OUTPUT];
    let mut total: u64 = 0;
    for f in files {
        anyhow::ensure!(
            known.contains(&f.name.as_str()),
            "node `{node}`: unexpected file {:?} in the result",
            f.name
        );
        total = total.saturating_add(f.size);
    }
    anyhow::ensure!(total <= MAX_RESULT, "node `{node}`: the result is too big");
    Ok(())
}

/// Held while a result goes into a checkout: two steps of a parallel group share one.
static APPLYING: Mutex<()> = Mutex::new(());

/// Brings the result to the checkout: the changed files, and the new commits when the branch is
/// still where it was sent from. A file changed here in the meantime and there too is an error,
/// found before any file is touched. After any other failure, or a crash, a repeat goes on from
/// where this one stopped.
fn apply(home: &Path, sent: &mut Sent, token: &str, dir: &Path) -> anyhow::Result<()> {
    let _applying = APPLYING.lock().unwrap();
    let top = sent.top.clone();
    let r = result_ref(token);
    let bundle = dir.join(BUNDLE).to_string_lossy().to_string();
    git(
        &top,
        &[
            "fetch",
            "-q",
            "--no-tags",
            "--no-write-fetch-head",
            &bundle,
            &format!("+{r}:{r}"),
        ],
    )?;
    let head = git(&top, &["rev-parse", "--verify", &format!("{r}^")])?;
    let patch = dir.join("result.patch");
    let conflict = "its changes do not apply";
    let plan = match &sent.plan {
        Some(plan) => plan.clone(),
        None => {
            diff(&top, &sent.snapshot, &r, &patch)?;
            let from = tree::snapshot(&top)?;
            let to = tree::patched(&top, &from, &patch).context(conflict)?;
            let plan = Plan { from, to };
            // the files not in a snapshot (ignored ones, secrets) can be in the way too
            tree::progress(&top, &plan.from, &plan.to).context(conflict)?;
            sent.plan = Some(plan.clone());
            sent.save(home, token)?;
            plan
        }
    };
    let now = tree::progress(&top, &plan.from, &plan.to).context(conflict)?;
    if now != plan.to {
        diff(&top, &now, &plan.to, &patch)?;
        let patch = patch.to_string_lossy();
        git(&top, &["apply", "--whitespace=nowarn", &patch])
            .map_err(|e| NotNow(format!("its changes could not be written: {e:#}")))?;
    }
    let here = git(&top, &["rev-parse", "--verify", "HEAD"])?;
    if head == sent.head || head == here {
        return Ok(());
    }
    if here == sent.head && git(&top, &["merge-base", "--is-ancestor", &here, &head]).is_ok() {
        // the files are there already: only the branch and the index move
        git(&top, &["reset", "-q", "--mixed", &head]).map_err(|e| {
            NotNow(format!(
                "its changes are in the worktree, but the branch could not move to its commit \
                 {head}: {e:#}"
            ))
        })?;
    } else {
        dwarn!(
            "engine",
            "step {token}: its commits do not continue {here}; their changes are uncommitted"
        );
    }
    Ok(())
}

/// Writes the difference between trees `from` and `to` to file `patch`.
fn diff(top: &Path, from: &str, to: &str, patch: &Path) -> anyhow::Result<()> {
    let output = format!("--output={}", patch.display());
    let form = ["-r", "-p", "--binary", "--full-index", "--no-renames"];
    git(
        top,
        &[&["diff-tree"], &form[..], &[&output, from, to]].concat(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_has_only_known_files() {
        let f = |name: &str, size| MoveFile {
            name: name.into(),
            size,
        };
        assert!(check_files("gpu", &[f(BUNDLE, 10), f(OUTPUT, 0)]).is_ok());
        for bad in ["../x", "/etc/passwd", "run/task.md", ""] {
            assert!(check_files("gpu", &[f(bad, 1)]).is_err(), "{bad:?}");
        }
        assert!(check_files("gpu", &[f(BUNDLE, u64::MAX), f(OUTPUT, 1)]).is_err());
    }

    const TOKEN: &str = "t1";

    fn g(dir: &Path, args: &[&str]) -> String {
        let user = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let sign = ["-c", "commit.gpgsign=false"];
        git(dir, &[&user[..], &sign, args].concat()).unwrap()
    }

    /// A checkout a step was sent from, and the package of its result: `edited` changed at the
    /// end, `gone` deleted, `made` new and committed there.
    struct Outcome {
        root: PathBuf,
        top: PathBuf,
        dir: PathBuf,
        sent: Sent,
        /// the node's commit
        head: String,
    }

    impl Drop for Outcome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Outcome {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("pa-apply-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let (top, node, dir) = (root.join("here"), root.join("node"), root.join("package"));
            for d in [&top, &dir] {
                std::fs::create_dir_all(d).unwrap();
            }
            g(&top, &["init", "-q", "-b", "main"]);
            let lines: String = (0..20).map(|i| format!("{i}\n")).collect();
            std::fs::write(top.join("edited"), &lines).unwrap();
            std::fs::write(top.join("gone"), "g\n").unwrap();
            g(&top, &["add", "."]);
            g(&top, &["commit", "-q", "-m", "init"]);
            let sent_head = g(&top, &["rev-parse", "HEAD"]);
            let snapshot = commit_snapshot(&top, &sent_head).unwrap();

            g(&root, &["clone", "-q", "here", "node"]);
            std::fs::write(node.join("made"), "m\n").unwrap();
            g(&node, &["add", "made"]);
            g(&node, &["commit", "-q", "-m", "made there"]);
            let head = g(&node, &["rev-parse", "HEAD"]);
            std::fs::write(node.join("edited"), format!("{lines}end\n")).unwrap();
            std::fs::remove_file(node.join("gone")).unwrap();
            let result = commit_snapshot(&node, &head).unwrap();
            let r = result_ref(TOKEN);
            g(&node, &["update-ref", &r, &result]);
            let bundle = dir.join(BUNDLE).to_string_lossy().to_string();
            let range = [&r, "--not", &sent_head];
            g(
                &node,
                &[&["bundle", "create", "-q", &bundle], &range[..]].concat(),
            );
            let sent = Sent {
                top: top.clone(),
                head: sent_head,
                snapshot,
                applied: false,
                plan: None,
            };
            Self {
                root,
                top,
                dir,
                sent,
                head,
            }
        }

        fn apply(&mut self) -> anyhow::Result<()> {
            apply(&self.root, &mut self.sent, TOKEN, &self.dir)
        }

        /// As after a restart: only what was saved is known.
        fn reload(&mut self) {
            self.sent = Sent::load(&self.root, TOKEN).expect("saved before the first change");
        }

        fn assert_applied(&self) {
            assert_eq!(g(&self.top, &["rev-parse", "HEAD"]), self.head);
            assert_eq!(
                g(&self.top, &["status", "--porcelain"]),
                "M edited\n D gone"
            );
            let edited = std::fs::read_to_string(self.top.join("edited")).unwrap();
            assert!(edited.ends_with("19\nend\n"), "{edited}");
            assert_eq!(edited.matches("end").count(), 1);
        }
    }

    /// The daemon died before it saved that the result is in.
    #[test]
    fn an_applied_result_is_recognised() {
        let mut t = Outcome::new("again");
        // merged with an edit made here meanwhile: the files are as in neither side alone
        let here = std::fs::read_to_string(t.top.join("edited")).unwrap();
        std::fs::write(t.top.join("edited"), format!("mine\n{here}")).unwrap();
        t.apply().unwrap();
        t.assert_applied();
        t.reload();
        t.apply().unwrap();
        t.assert_applied();
        let edited = std::fs::read_to_string(t.top.join("edited")).unwrap();
        assert!(edited.starts_with("mine\n0\n"), "{edited}");
    }

    #[test]
    fn a_result_applied_half_way_is_completed() {
        let mut t = Outcome::new("half");
        t.apply().unwrap();
        t.reload();
        // back to where the patch had only written `made`
        g(&t.top, &["reset", "-q", &t.sent.head]);
        g(&t.top, &["checkout", "-q", "--", "edited", "gone"]);
        assert!(t.top.join("made").exists());
        t.apply().unwrap();
        t.assert_applied();
    }

    #[test]
    fn a_locked_index_delays_the_branch_only() {
        let mut t = Outcome::new("lock");
        let lock = t.top.join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        for _ in 0..2 {
            let e = t.apply().unwrap_err();
            assert!(e.is::<NotNow>(), "{e:#}");
            let e = e.to_string();
            assert!(e.contains("the branch could not move"), "{e}");
            assert!(e.contains("index.lock"), "{e}");
            assert!(t.top.join("made").exists());
            t.reload();
        }
        std::fs::remove_file(&lock).unwrap();
        t.apply().unwrap();
        t.assert_applied();
    }

    #[test]
    fn a_conflict_changes_nothing() {
        for (tag, file) in [("theirs", "edited"), ("new", "made")] {
            let mut t = Outcome::new(tag);
            std::fs::write(t.top.join(file), "mine\n").unwrap();
            if file == "made" {
                // not in the snapshot, but in the way
                std::fs::write(t.top.join(".git/info/exclude"), "made\n").unwrap();
            }
            let status = g(&t.top, &["status", "--porcelain"]);
            let e = t.apply().unwrap_err();
            assert!(
                !e.is::<NotNow>() && format!("{e:#}").contains("do not apply"),
                "{e:#}"
            );
            assert_eq!(t.sent.plan, None);
            assert_eq!(g(&t.top, &["status", "--porcelain"]), status);
            assert_eq!(std::fs::read_to_string(t.top.join(file)).unwrap(), "mine\n");
        }
    }

    #[test]
    fn only_a_step_of_a_node_has_a_node() {
        assert_eq!(on_node("a1b2c3d4"), None);
        assert_eq!(on_node("gpu:a1b2c3d4"), Some(("gpu", "a1b2c3d4")));
    }

    #[test]
    fn copy_inputs_copies_portable_handoff_and_context_regular_files_only() {
        let dir = std::env::temp_dir().join(format!("pa-copy-inputs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("src");
        let dst = dir.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("task.md"), "task").unwrap();
        std::fs::write(src.join("handoff-a.md"), "h").unwrap();
        std::fs::write(src.join("portable-handoff-a.md"), "ph").unwrap();
        std::fs::write(src.join("context-b.md"), "ctx").unwrap();
        std::fs::write(dir.join("secret"), "secret").unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), src.join("portable-handoff-link.md"))
            .unwrap();

        copy_inputs(&src, &dst).unwrap();
        assert_eq!(
            std::fs::read_to_string(dst.join("task.md")).unwrap(),
            "task"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("handoff-a.md")).unwrap(),
            "h"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("portable-handoff-a.md")).unwrap(),
            "ph"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("context-b.md")).unwrap(),
            "ctx"
        );
        assert!(!dst.join("portable-handoff-link.md").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
