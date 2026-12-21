//! Bounded worker pool for blocking daemon RPCs (`fs`, `git`, `github`, `control`, etc.)
//! dispatched from the non-blocking `mio` event loop, with cooperative cancellation on disconnect.

use super::dispatch::dispatch_cancellable_with_role;
use super::{ClientRole, ServerResponse};
use crate::manager::Manager;
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use protoagent_protocol::Request;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

const RPC_QUEUE_CAP: usize = 256;

pub(super) struct RpcJob {
    pub(super) token: mio::Token,
    pub(super) req_id: u64,
    pub(super) req: Request,
    pub(super) role: ClientRole,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) manager: Arc<Manager>,
}

pub(super) struct RpcResult {
    pub(super) token: mio::Token,
    pub(super) resp: ServerResponse,
}

pub(super) struct WorkerPool {
    tx: Option<Sender<RpcJob>>,
    results_rx: Receiver<RpcResult>,
    handles: Vec<JoinHandle<()>>,
}

impl WorkerPool {
    pub(super) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let workers = (protoagent_sys::cores() as usize).clamp(4, 16);
        let (job_tx, job_rx) = bounded::<RpcJob>(RPC_QUEUE_CAP);
        let (res_tx, res_rx) = crossbeam_channel::unbounded::<RpcResult>();
        let mut handles = Vec::with_capacity(workers);
        for i in 0..workers {
            let rx = job_rx.clone();
            let tx = res_tx.clone();
            let wake = Arc::clone(&wake);
            match std::thread::Builder::new()
                .name(format!("rpc-worker-{i}"))
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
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
                        let _ = tx.send(RpcResult {
                            token: job.token,
                            resp,
                        });
                        wake();
                    }
                }) {
                Ok(h) => handles.push(h),
                Err(e) => dwarn!("daemon", "spawn rpc-worker-{i}: {e}"),
            }
        }
        Self {
            tx: Some(job_tx),
            results_rx: res_rx,
            handles,
        }
    }

    pub(super) fn try_submit(&self, job: RpcJob) -> Result<(), Box<RpcJob>> {
        let Some(tx) = &self.tx else {
            return Err(Box::new(job));
        };
        match tx.try_send(job) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(j) | TrySendError::Disconnected(j)) => Err(Box::new(j)),
        }
    }

    pub(super) fn try_recv_result(&self) -> Option<RpcResult> {
        self.results_rx.try_recv().ok()
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.tx.take();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}
