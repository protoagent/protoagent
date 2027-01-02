//! Bounded worker pools for blocking daemon RPCs and cold `Attach` preparation dispatched
//! from the `tokio` Unix socket server, with cooperative cancellation on disconnect.
//!
//! Fast in-memory/control RPCs run on a dedicated `rpc-fast-*` pool so slow disk, git,
//! network, spawn, or cold attach jobs on `rpc-io-*` cannot head-of-line block interactive
//! control commands. Replies return directly to the requesting connection task over
//! `tokio::sync::oneshot`.

use super::dispatch::dispatch_cancellable_with_role;
use super::{prepare_attach, ClientRole, PreparedAttach, ServerResponse};
use crate::manager::Manager;
use crate::registry::Session;
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use protoagent_protocol::{Request, RuntimeMetrics};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use tokio::sync::oneshot;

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
        | Request::IntakeStatus { .. }
        | Request::IntakeAction { .. }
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

/// Stable runtime and worker-pool metrics handle shared with RPC worker threads.
/// Deliberately holds no `Sender<WorkerJob>` clones so `WorkerPool::drop` always closes queues
/// and joins worker threads cleanly.
pub(crate) struct WorkerPoolMetrics {
    rt_handle: tokio::runtime::Handle,
    fast_queued: Arc<AtomicUsize>,
    fast_in_flight: Arc<AtomicUsize>,
    io_queued: Arc<AtomicUsize>,
    io_in_flight: Arc<AtomicUsize>,
}

impl WorkerPoolMetrics {
    fn new(rt_handle: tokio::runtime::Handle) -> Self {
        Self {
            rt_handle,
            fast_queued: Arc::new(AtomicUsize::new(0)),
            fast_in_flight: Arc::new(AtomicUsize::new(0)),
            io_queued: Arc::new(AtomicUsize::new(0)),
            io_in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Captures a point-in-time snapshot of stable Tokio runtime and worker-pool metrics.
    pub(crate) fn snapshot(&self) -> RuntimeMetrics {
        let rt = self.rt_handle.metrics();
        RuntimeMetrics {
            num_workers: rt.num_workers(),
            num_alive_tasks: rt.num_alive_tasks(),
            global_queue_depth: rt.global_queue_depth(),
            rpc_fast_queue_depth: self.fast_queued.load(Ordering::Acquire),
            rpc_fast_in_flight: self.fast_in_flight.load(Ordering::Acquire),
            rpc_io_queue_depth: self.io_queued.load(Ordering::Acquire),
            rpc_io_in_flight: self.io_in_flight.load(Ordering::Acquire),
        }
    }
}

struct CounterGuard {
    counter: Arc<AtomicUsize>,
}

impl CounterGuard {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

impl Drop for CounterGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

struct QueuedJob {
    job: WorkerJob,
    _queued: CounterGuard,
}

pub(super) struct RpcJob {
    pub(super) req_id: u64,
    pub(super) req: Request,
    pub(super) role: ClientRole,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) manager: Arc<Manager>,
    pub(super) reply: oneshot::Sender<ServerResponse>,
}

pub(super) struct AttachJob {
    pub(super) session: Arc<Session>,
    pub(super) after_off: u64,
    pub(super) feed: bool,
    pub(super) wake: Arc<dyn Fn() + Send + Sync>,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) reply: oneshot::Sender<PreparedAttach>,
}

pub(super) enum WorkerJob {
    Rpc(Box<RpcJob>),
    Attach(AttachJob),
}

impl WorkerJob {
    pub(super) fn req_id(&self) -> u64 {
        match self {
            WorkerJob::Rpc(j) => j.req_id,
            WorkerJob::Attach(_) => 0,
        }
    }

    fn is_fast(&self) -> bool {
        match self {
            WorkerJob::Rpc(j) => is_fast_request(&j.req),
            WorkerJob::Attach(_) => false,
        }
    }
}

pub(super) struct WorkerPool {
    fast_tx: Option<Sender<QueuedJob>>,
    slow_tx: Option<Sender<QueuedJob>>,
    metrics: Arc<WorkerPoolMetrics>,
    handles: Vec<JoinHandle<()>>,
}

fn spawn_workers(
    prefix: &str,
    count: usize,
    job_rx: Receiver<QueuedJob>,
    in_flight: Arc<AtomicUsize>,
    metrics: Arc<WorkerPoolMetrics>,
    handles: &mut Vec<JoinHandle<()>>,
) {
    for i in 0..count {
        let rx = job_rx.clone();
        let in_flight = Arc::clone(&in_flight);
        let metrics = Arc::clone(&metrics);
        match std::thread::Builder::new()
            .name(format!("{prefix}-{i}"))
            .spawn(move || {
                while let Ok(QueuedJob { job, _queued }) = rx.recv() {
                    drop(_queued);
                    let in_flight_guard = CounterGuard::new(Arc::clone(&in_flight));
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
                                Some(&metrics),
                            );
                            resp.id = job.req_id;
                            if job.cancel.load(Ordering::Acquire) {
                                continue;
                            }
                            // Drop before sending the reply so callers immediately observe zero
                            // in-flight work upon receiving the response.
                            drop(in_flight_guard);
                            let _ = job.reply.send(resp);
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
                            drop(in_flight_guard);
                            if let Err(prepared) = job.reply.send(prepared) {
                                job.session.hub.unsubscribe(prepared.sub_id);
                            }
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
    pub(super) fn new(rt_handle: tokio::runtime::Handle) -> Self {
        let cores = protoagent_sys::cores() as usize;
        let fast_workers = (cores / 2).clamp(2, 4);
        let io_workers = cores.clamp(4, 16);
        Self::with_sizing(rt_handle, fast_workers, io_workers, RPC_QUEUE_CAP)
    }

    fn with_sizing(
        rt_handle: tokio::runtime::Handle,
        fast_workers: usize,
        io_workers: usize,
        queue_cap: usize,
    ) -> Self {
        let metrics = Arc::new(WorkerPoolMetrics::new(rt_handle));
        let (fast_tx, fast_rx) = bounded::<QueuedJob>(queue_cap);
        let (slow_tx, slow_rx) = bounded::<QueuedJob>(queue_cap);
        let mut handles = Vec::with_capacity(fast_workers + io_workers);
        spawn_workers(
            "rpc-fast",
            fast_workers,
            fast_rx,
            Arc::clone(&metrics.fast_in_flight),
            Arc::clone(&metrics),
            &mut handles,
        );
        spawn_workers(
            "rpc-io",
            io_workers,
            slow_rx,
            Arc::clone(&metrics.io_in_flight),
            Arc::clone(&metrics),
            &mut handles,
        );
        Self {
            fast_tx: Some(fast_tx),
            slow_tx: Some(slow_tx),
            metrics,
            handles,
        }
    }

    #[cfg(test)]
    pub(super) fn metrics(&self) -> Arc<WorkerPoolMetrics> {
        Arc::clone(&self.metrics)
    }

    pub(super) fn try_submit(&self, job: WorkerJob) -> Result<(), Box<WorkerJob>> {
        let (tx, queued_counter) = if job.is_fast() {
            (&self.fast_tx, &self.metrics.fast_queued)
        } else {
            (&self.slow_tx, &self.metrics.io_queued)
        };
        let Some(tx) = tx else {
            return Err(Box::new(job));
        };
        let queued = QueuedJob {
            job,
            _queued: CounterGuard::new(Arc::clone(queued_counter)),
        };
        match tx.try_send(queued) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(q) | TrySendError::Disconnected(q)) => Err(Box::new(q.job)),
        }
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
    use protoagent_protocol::AttachMode;

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_time()
            .build()
            .expect("test tokio runtime")
    }

    fn temp_manager(tag: &str) -> (std::path::PathBuf, Arc<Manager>) {
        let dir = std::env::temp_dir().join(format!("pa-wp-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let manager = Arc::new(Manager::new(dir.clone(), std::process::id() as i32));
        (dir, manager)
    }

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
        assert!(!is_fast_request(&Request::IntakeStatus {
            workdir: "/tmp".into(),
        }));
        assert!(!is_fast_request(&Request::IntakeAction {
            workdir: "/tmp".into(),
            action: protoagent_protocol::IntakeActionKind::PauseIntake,
        }));
    }

    #[test]
    fn health_job_reports_live_runtime_and_resets_counters() {
        let rt = test_runtime();
        let (dir, manager) = temp_manager("live");
        let pool = WorkerPool::with_sizing(rt.handle().clone(), 1, 1, 4);
        let (tx, rx) = oneshot::channel();
        assert!(
            pool.try_submit(WorkerJob::Rpc(Box::new(RpcJob {
                req_id: 7,
                req: Request::Health,
                role: ClientRole::Human,
                cancel: Arc::new(AtomicBool::new(false)),
                manager: Arc::clone(&manager),
                reply: tx,
            })))
            .is_ok(),
            "submit health"
        );

        let resp = rx.blocking_recv().expect("health response");
        assert!(resp.ok);
        assert_eq!(resp.id, 7);
        let health: protoagent_protocol::Health =
            serde_json::from_str(resp.data.expect("health data").get()).expect("decode health");
        let runtime = health.runtime.expect("runtime metrics populated");
        assert_eq!(runtime.num_workers, 2);
        assert!(
            runtime.rpc_fast_in_flight >= 1,
            "health executes on rpc-fast: {runtime:?}"
        );

        // Immediately after receiving a reply (no sleep), in-flight and queued counts must be 0.
        let after = pool.metrics().snapshot();
        assert_eq!(after.rpc_fast_queue_depth, 0);
        assert_eq!(after.rpc_fast_in_flight, 0);
        assert_eq!(after.rpc_io_queue_depth, 0);
        assert_eq!(after.rpc_io_in_flight, 0);

        for req_id in 8..58u64 {
            let (tx, rx) = oneshot::channel();
            assert!(
                pool.try_submit(WorkerJob::Rpc(Box::new(RpcJob {
                    req_id,
                    req: Request::List,
                    role: ClientRole::Human,
                    cancel: Arc::new(AtomicBool::new(false)),
                    manager: Arc::clone(&manager),
                    reply: tx,
                })))
                .is_ok(),
                "submit list {req_id}"
            );
            assert!(rx.blocking_recv().expect("list response").ok);
            assert_eq!(
                pool.metrics().snapshot().rpc_fast_in_flight,
                0,
                "in-flight count must drop before reply delivery on req {req_id}"
            );
        }
        drop(pool);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_queue_and_cancelled_jobs_reset_counters_without_leaking() {
        let rt = test_runtime();
        let (dir, manager) = temp_manager("sat");
        let metrics = Arc::new(WorkerPoolMetrics::new(rt.handle().clone()));
        let (fast_tx, hold_fast_rx) = bounded::<QueuedJob>(1);
        let (slow_tx, slow_rx) = bounded::<QueuedJob>(1);
        let mut handles = Vec::new();
        spawn_workers(
            "rpc-io-test",
            1,
            slow_rx,
            Arc::clone(&metrics.io_in_flight),
            Arc::clone(&metrics),
            &mut handles,
        );
        let pool = WorkerPool {
            fast_tx: Some(fast_tx),
            slow_tx: Some(slow_tx),
            metrics,
            handles,
        };

        // With `hold_fast_rx` alive and cap 1, first job sits queued, second fails as full.
        let (tx1, _rx1) = oneshot::channel();
        let cancel1 = Arc::new(AtomicBool::new(false));
        assert!(
            pool.try_submit(WorkerJob::Rpc(Box::new(RpcJob {
                req_id: 1,
                req: Request::Health,
                role: ClientRole::Human,
                cancel: Arc::clone(&cancel1),
                manager: Arc::clone(&manager),
                reply: tx1,
            })))
            .is_ok(),
            "first queued"
        );
        assert_eq!(pool.metrics().snapshot().rpc_fast_queue_depth, 1);

        let (tx2, _rx2) = oneshot::channel();
        let err = pool
            .try_submit(WorkerJob::Rpc(Box::new(RpcJob {
                req_id: 2,
                req: Request::Health,
                role: ClientRole::Human,
                cancel: Arc::new(AtomicBool::new(false)),
                manager: Arc::clone(&manager),
                reply: tx2,
            })))
            .expect_err("second rejected when full");
        assert_eq!(err.req_id(), 2);
        // Queue depth must remain 1, never drifting to 2 on rejection.
        assert_eq!(pool.metrics().snapshot().rpc_fast_queue_depth, 1);

        // Draining the receiver resets depth to 0; submitting to a disconnected queue keeps it 0.
        let _ = hold_fast_rx.try_recv();
        assert_eq!(pool.metrics().snapshot().rpc_fast_queue_depth, 0);
        drop(hold_fast_rx);
        let (tx_disc, _rx_disc) = oneshot::channel();
        let err_disc = pool
            .try_submit(WorkerJob::Rpc(Box::new(RpcJob {
                req_id: 4,
                req: Request::Health,
                role: ClientRole::Human,
                cancel: Arc::new(AtomicBool::new(false)),
                manager: Arc::clone(&manager),
                reply: tx_disc,
            })))
            .expect_err("disconnected queue rejected");
        assert_eq!(err_disc.req_id(), 4);
        assert_eq!(pool.metrics().snapshot().rpc_fast_queue_depth, 0);

        // Cancelled I/O job still cleans up its queued and in-flight counters.
        let (tx3, rx3) = oneshot::channel();
        let cancel3 = Arc::new(AtomicBool::new(true));
        assert!(
            pool.try_submit(WorkerJob::Rpc(Box::new(RpcJob {
                req_id: 3,
                req: Request::Machine,
                role: ClientRole::Human,
                cancel: cancel3,
                manager,
                reply: tx3,
            })))
            .is_ok(),
            "submit cancelled io job"
        );
        assert!(rx3.blocking_recv().is_err(), "cancelled job sends no reply");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let snap = pool.metrics().snapshot();
            if snap.rpc_io_queue_depth == 0 && snap.rpc_io_in_flight == 0 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "stuck io: {snap:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        drop(pool);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
