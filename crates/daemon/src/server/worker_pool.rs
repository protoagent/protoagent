//! Bounded worker pools for blocking daemon RPCs and cold `Attach` preparation dispatched
//! from the non-blocking `mio` event loop, with cooperative cancellation on disconnect.
//!
//! Fast in-memory/control RPCs run on a dedicated `rpc-fast-*` pool so slow disk, git,
//! network, spawn, or cold attach jobs on `rpc-io-*` cannot head-of-line block interactive
//! control commands.

use super::dispatch::dispatch_cancellable_with_role;
use super::{prepare_attach, ClientRole, PreparedAttach, ServerResponse};
use crate::manager::Manager;
use crate::registry::Session;
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use protoagent_protocol::{AttachMode, Request};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

const RPC_QUEUE_CAP: usize = 256;

/// Routes latency-sensitive in-memory/control RPCs to the fast pool and disk/git/network/spawn
/// RPCs to the I/O pool. Exhaustive match so new `Request` variants are classified explicitly.
pub(crate) fn is_fast_request(req: &Request) -> bool {
    match req {
        Request::List
        | Request::Health
        | Request::SetColor { .. }
        | Request::Signal { .. }
        | Request::Input { .. }
        | Request::SessionPermission { .. }
        | Request::SessionControl { .. }
        | Request::AnswerPermission { .. }
        | Request::Control { .. }
        | Request::Resize { .. }
        | Request::Notify { .. }
        | Request::Hook { .. }
        | Request::Screen { .. }
        | Request::Handoff { .. }
        | Request::RunLink { .. } => true,
        Request::Create { .. }
        | Request::Ensure { .. }
        | Request::Stop { .. }
        | Request::Halt { .. }
        | Request::NodeConfig { .. }
        | Request::SetProjectSecret { .. }
        | Request::Artifacts { .. }
        | Request::ReadFile { .. }
        | Request::WriteFile { .. }
        | Request::ListFiles { .. }
        | Request::StatFile { .. }
        | Request::CreateDir { .. }
        | Request::RenamePath { .. }
        | Request::DeletePath { .. }
        | Request::FindFiles { .. }
        | Request::SearchFiles { .. }
        | Request::ReplaceInFiles { .. }
        | Request::GitFileDiff { .. }
        | Request::GitRepoStatus { .. }
        | Request::GitRevertFile { .. }
        | Request::Restart { .. }
        | Request::Delete { .. }
        | Request::AssignmentNew { .. }
        | Request::AssignmentOpen { .. }
        | Request::AssignmentUpdate { .. }
        | Request::AssignmentDelete { .. }
        | Request::AssignmentOrder { .. }
        | Request::Projects
        | Request::ProjectForget { .. }
        | Request::ProjectCreate { .. }
        | Request::ListDirs { .. }
        | Request::Assignments { .. }
        | Request::Machine
        | Request::Project { .. }
        | Request::Github { .. }
        | Request::Linear { .. }
        | Request::GithubPr { .. }
        | Request::GithubMerge { .. }
        | Request::GithubCiLog { .. }
        | Request::GithubPrOverview { .. }
        | Request::GithubPrFileDiff { .. }
        | Request::GithubPrImageDiff { .. }
        | Request::GithubJobLog { .. }
        | Request::GithubPrAction { .. }
        | Request::Watch
        | Request::WatchDelta
        | Request::Activity { .. }
        | Request::Pipelines { .. }
        | Request::RunStart { .. }
        | Request::Runs { .. }
        | Request::RunAction { .. }
        | Request::RunReplay { .. }
        | Request::RunDelete { .. }
        | Request::MovePlan { .. }
        | Request::MoveExport { .. }
        | Request::MoveRead { .. }
        | Request::MoveWrite { .. }
        | Request::MoveReadPacked { .. }
        | Request::MoveWritePacked { .. }
        | Request::MoveImport { .. }
        | Request::StepStart { .. }
        | Request::StepPoll { .. }
        | Request::StepDrop { .. }
        | Request::RoleSave { .. }
        | Request::RoleDelete { .. }
        | Request::RoleStar { .. }
        | Request::RoleMarkRun { .. }
        | Request::BudgetSet { .. }
        | Request::AgentCatalog { .. }
        | Request::SessionPrompt { .. }
        | Request::BlobPut { .. }
        | Request::BlobGet { .. }
        | Request::FlushWireRing { .. }
        | Request::Attach { .. } => false,
    }
}

pub(super) struct RpcJob {
    pub(super) token: mio::Token,
    pub(super) req_id: u64,
    pub(super) req: Request,
    pub(super) role: ClientRole,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) manager: Arc<Manager>,
}

pub(super) struct AttachJob {
    pub(super) token: mio::Token,
    pub(super) req_id: u64,
    pub(super) session: Arc<Session>,
    pub(super) after_off: u64,
    pub(super) feed: bool,
    pub(super) mode: AttachMode,
    pub(super) wake: Arc<dyn Fn() + Send + Sync>,
    pub(super) cancel: Arc<AtomicBool>,
}

pub(super) enum WorkerJob {
    Rpc(Box<RpcJob>),
    Attach(AttachJob),
}

impl WorkerJob {
    pub(super) fn req_id(&self) -> u64 {
        match self {
            WorkerJob::Rpc(j) => j.req_id,
            WorkerJob::Attach(j) => j.req_id,
        }
    }

    fn is_fast(&self) -> bool {
        match self {
            WorkerJob::Rpc(j) => is_fast_request(&j.req),
            WorkerJob::Attach(_) => false,
        }
    }
}

pub(super) enum WorkerResult {
    Rpc {
        token: mio::Token,
        resp: ServerResponse,
    },
    Attach {
        token: mio::Token,
        req_id: u64,
        session: Arc<Session>,
        after_off: u64,
        mode: AttachMode,
        prepared: PreparedAttach,
    },
}

pub(super) struct WorkerPool {
    fast_tx: Option<Sender<WorkerJob>>,
    slow_tx: Option<Sender<WorkerJob>>,
    results_rx: Receiver<WorkerResult>,
    handles: Vec<JoinHandle<()>>,
}

fn spawn_workers(
    prefix: &str,
    count: usize,
    job_rx: Receiver<WorkerJob>,
    res_tx: Sender<WorkerResult>,
    wake: Arc<dyn Fn() + Send + Sync>,
    handles: &mut Vec<JoinHandle<()>>,
) {
    for i in 0..count {
        let rx = job_rx.clone();
        let tx = res_tx.clone();
        let wake = Arc::clone(&wake);
        match std::thread::Builder::new()
            .name(format!("{prefix}-{i}"))
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    match job {
                        WorkerJob::Rpc(job) => {
                            if job.cancel.load(Ordering::Acquire) {
                                continue;
                            }
                            let mut resp = dispatch_cancellable_with_role(
                                &job.manager,
                                job.req,
                                &job.cancel,
                                &job.role,
                            );
                            resp.id = job.req_id;
                            if job.cancel.load(Ordering::Acquire) {
                                continue;
                            }
                            let _ = tx.send(WorkerResult::Rpc {
                                token: job.token,
                                resp,
                            });
                            wake();
                        }
                        WorkerJob::Attach(job) => {
                            if job.cancel.load(Ordering::Acquire) {
                                continue;
                            }
                            let prepared = prepare_attach(
                                &job.session,
                                job.after_off,
                                job.feed,
                                Some(Arc::clone(&job.wake)),
                            );
                            if job.cancel.load(Ordering::Acquire) {
                                job.session.hub.unsubscribe(prepared.sub_id);
                                continue;
                            }
                            let sub_id = prepared.sub_id;
                            let session = Arc::clone(&job.session);
                            if tx
                                .send(WorkerResult::Attach {
                                    token: job.token,
                                    req_id: job.req_id,
                                    session: job.session,
                                    after_off: job.after_off,
                                    mode: job.mode,
                                    prepared,
                                })
                                .is_err()
                            {
                                session.hub.unsubscribe(sub_id);
                                continue;
                            }
                            wake();
                        }
                    }
                }
            }) {
            Ok(h) => handles.push(h),
            Err(e) => dwarn!("daemon", "spawn {prefix}-{i}: {e}"),
        }
    }
}

impl WorkerPool {
    pub(super) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let cores = protoagent_sys::cores() as usize;
        let fast_workers = (cores / 2).clamp(2, 4);
        let io_workers = cores.clamp(4, 16);
        let (fast_tx, fast_rx) = bounded::<WorkerJob>(RPC_QUEUE_CAP);
        let (slow_tx, slow_rx) = bounded::<WorkerJob>(RPC_QUEUE_CAP);
        let (res_tx, res_rx) = crossbeam_channel::unbounded::<WorkerResult>();
        let mut handles = Vec::with_capacity(fast_workers + io_workers);
        spawn_workers(
            "rpc-fast",
            fast_workers,
            fast_rx,
            res_tx.clone(),
            Arc::clone(&wake),
            &mut handles,
        );
        spawn_workers("rpc-io", io_workers, slow_rx, res_tx, wake, &mut handles);
        Self {
            fast_tx: Some(fast_tx),
            slow_tx: Some(slow_tx),
            results_rx: res_rx,
            handles,
        }
    }

    pub(super) fn try_submit(&self, job: WorkerJob) -> Result<(), Box<WorkerJob>> {
        let tx = if job.is_fast() {
            &self.fast_tx
        } else {
            &self.slow_tx
        };
        let Some(tx) = tx else {
            return Err(Box::new(job));
        };
        match tx.try_send(job) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(j) | TrySendError::Disconnected(j)) => Err(Box::new(j)),
        }
    }

    pub(super) fn try_recv_result(&self) -> Option<WorkerResult> {
        self.results_rx.try_recv().ok()
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.fast_tx.take();
        self.slow_tx.take();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_fast_control_and_slow_io_requests() {
        assert!(is_fast_request(&Request::List));
        assert!(is_fast_request(&Request::Health));
        assert!(is_fast_request(&Request::Input {
            name: "s".into(),
            data: "hi".into(),
        }));
        assert!(is_fast_request(&Request::Resize {
            name: "s".into(),
            cols: 80,
            rows: 24,
        }));
        assert!(is_fast_request(&Request::Handoff {
            name: "s".into(),
            blocked: None,
            verdict: None,
        }));

        assert!(!is_fast_request(&Request::Attach {
            name: "s".into(),
            after_off: 0,
            feed: true,
            mode: AttachMode::Interactive,
        }));
        assert!(!is_fast_request(&Request::FindFiles {
            root: "/tmp".into(),
            limit: 100,
        }));
        assert!(!is_fast_request(&Request::GithubPr {
            url: "https://github.com/org/repo/pull/1".into(),
        }));
        assert!(!is_fast_request(&Request::Create {
            name: "s".into(),
            profile: "claude".into(),
            workdir: "/tmp".into(),
            env: Default::default(),
        }));
    }
}
