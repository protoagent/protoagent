//! Split async I/O pools isolating `blob-io` (off-shard SHA-256 + atomic blob writes) from
//! `fs-callbacks` (allowlist-contained agent `fs/read_text_file` and `fs/write_text_file`).
//!
//! Zero `tokio` and zero blocking filesystem work on `out-mux-<k>`:
//! - `"blob-io"` is 1 dedicated `std::thread` with `crossbeam_channel::bounded(64)` so slow
//!   NFS/FUSE repo reads on `"fs-callbacks"` never stall `EmitFeed` blob commits.
//! - `"fs-callbacks"` is a pool of 3 `std::thread` workers (`2..=3`) with
//!   `crossbeam_channel::bounded(64)` enforcing strict allowlist containment (`cwd` +
//!   `additional_directories`, `read_only_workdir` write denial, and denylist for `~/.ssh`,
//!   `~/.aws`, `~/.protoagent`).

use crate::blobs::BlobStore;
use crate::driver_runtime::DriverMailbox;
use crossbeam_channel::{bounded, Sender, TrySendError};
use protoagent_core::driver::{HostCall, HostCallId, HostCallResult, HostReply, SpillId};
use serde_json::json;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

/// Bounded channel capacity for both `"blob-io"` and `"fs-callbacks"` queues.
pub const WORKER_QUEUE_CAP: usize = 64;
/// Number of isolated `"fs-callbacks"` worker threads (within the required `2..=3` range).
pub const FS_CALLBACK_WORKERS: usize = 3;
/// Maximum file size served by `fs/read_text_file` (8 MiB, matching `MAX_LINE_BYTES`).
pub const MAX_FS_READ_BYTES: u64 = 8 << 20;

static FS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Error returned when a worker queue is full or shutting down.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkerDispatchError {
    #[error("{pool} queue is full")]
    Full { pool: &'static str },
    #[error("{pool} worker pool is shut down")]
    Closed { pool: &'static str },
}

/// Spill request executed on the dedicated `"blob-io"` thread.
pub struct BlobSpillJob {
    pub session: String,
    pub spill_id: SpillId,
    pub mime: String,
    pub preview: String,
    pub bytes: Vec<u8>,
    pub mailbox: Arc<DriverMailbox>,
}

/// Off-shard redacted wire-ring flush request executed on `"blob-io"`.
pub struct WireFlushJob {
    pub path: PathBuf,
    pub chunk: Vec<u8>,
    pub disk_max_bytes: u64,
    /// Completion channels notified once the write finishes (used by `Request::FlushWireRing`).
    pub done: Vec<Sender<std::io::Result<()>>>,
}

/// Work item submitted to the dedicated `"blob-io"` worker thread.
pub enum BlobIoJob {
    Spill(BlobSpillJob),
    FlushWire(WireFlushJob),
    Fence(Sender<()>),
}

/// Dedicated single-thread `"blob-io"` worker for off-shard SHA-256, atomic blob persistence,
/// live stopped-only blob GC, and off-shard redacted wire-ring flushes.
pub struct BlobIoWorker {
    tx: Option<Sender<BlobIoJob>>,
    handle: Option<JoinHandle<()>>,
}

impl BlobIoWorker {
    pub fn spawn(
        blobs: Arc<BlobStore>,
        active_sessions: Arc<dyn Fn() -> HashSet<String> + Send + Sync>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = bounded::<BlobIoJob>(WORKER_QUEUE_CAP);
        let handle = thread::Builder::new()
            .name("blob-io".into())
            .spawn(move || {
                while let Ok(item) = rx.recv() {
                    match item {
                        BlobIoJob::Spill(job) => {
                            let reply = match blobs.put_bytes_with_preview(
                                &job.session,
                                &job.mime,
                                &job.bytes,
                                Some(&job.preview),
                            ) {
                                Ok(blob) => {
                                    // Snapshot running sessions at GC time so newly started or
                                    // stopped sessions are always reflected accurately.
                                    let active = active_sessions();
                                    if let Err(e) = blobs.gc(&active) {
                                        dwarn!("blob-io", "{}: blob gc failed: {e}", job.session);
                                    }
                                    HostReply::BlobPersisted {
                                        spill_id: job.spill_id,
                                        blob,
                                    }
                                }
                                Err(e) => HostReply::BlobFailed {
                                    spill_id: job.spill_id,
                                    reason: e.to_string(),
                                },
                            };
                            if let Err(e) = job.mailbox.push_blob_reply(reply) {
                                dwarn!(
                                    "blob-io",
                                    "{}: drop blob reply {:?}: {e}",
                                    job.session,
                                    job.spill_id
                                );
                            }
                        }
                        BlobIoJob::FlushWire(job) => {
                            let res = crate::driver_runtime::write_wire_chunk_capped(
                                &job.path,
                                &job.chunk,
                                job.disk_max_bytes,
                            );
                            if let Err(ref e) = res {
                                dwarn!(
                                    "blob-io",
                                    "wire ring flush {} failed: {e}",
                                    job.path.display()
                                );
                            }
                            for done in job.done {
                                let cloned = res
                                    .as_ref()
                                    .map(|&()| ())
                                    .map_err(|e| std::io::Error::new(e.kind(), e.to_string()));
                                let _ = done.send(cloned);
                            }
                        }
                        BlobIoJob::Fence(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    /// Non-blocking blob spill submission from `out-mux-<k>`.
    pub fn try_submit(&self, job: BlobSpillJob) -> Result<(), WorkerDispatchError> {
        self.try_send_job(BlobIoJob::Spill(job))
    }

    /// Non-blocking wire-ring flush submission from `out-mux-<k>` (zero fs I/O on shard).
    pub fn try_submit_wire_flush(&self, job: WireFlushJob) -> Result<(), WorkerDispatchError> {
        self.try_send_job(BlobIoJob::FlushWire(job))
    }

    /// Waits up to `timeout` for all previously queued `"blob-io"` jobs to finish.
    pub fn flush_pending(&self, timeout: std::time::Duration) -> bool {
        let Some(tx) = self.tx.as_ref() else {
            return true;
        };
        let deadline = std::time::Instant::now() + timeout;
        let (done_tx, done_rx) = bounded::<()>(1);
        if tx
            .send_timeout(
                BlobIoJob::Fence(done_tx),
                deadline.saturating_duration_since(std::time::Instant::now()),
            )
            .is_err()
        {
            return false;
        }
        done_rx
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .is_ok()
    }

    fn try_send_job(&self, job: BlobIoJob) -> Result<(), WorkerDispatchError> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(WorkerDispatchError::Closed { pool: "blob-io" });
        };
        match tx.try_send(job) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(WorkerDispatchError::Full { pool: "blob-io" }),
            Err(TrySendError::Disconnected(_)) => {
                Err(WorkerDispatchError::Closed { pool: "blob-io" })
            }
        }
    }
}

impl Drop for BlobIoWorker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Strict allowlist-first filesystem containment policy for agent `fs/*` callbacks.
///
/// Every path must resolve inside `cwd` or one of `additional_directories`, must not fall
/// inside any `denylist` directory (`~/.ssh`, `~/.aws`, `~/.protoagent` by default), and
/// writes are denied outright when `read_only_workdir` is `true`.
#[derive(Debug, Clone)]
pub struct FsPathPolicy {
    pub cwd: PathBuf,
    pub additional_directories: Vec<PathBuf>,
    pub read_only_workdir: bool,
    pub denylist: Vec<PathBuf>,
}

impl FsPathPolicy {
    /// Builds a policy rooted at `cwd` with default denylist entries (`~/.ssh`, `~/.aws`,
    /// `~/.protoagent` when `HOME` is set).
    pub fn new(
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        read_only_workdir: bool,
    ) -> Self {
        let mut denylist = Vec::new();
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                let h = PathBuf::from(home);
                denylist.push(h.join(".ssh"));
                denylist.push(h.join(".aws"));
                denylist.push(h.join(".protoagent"));
            }
        }
        Self {
            cwd,
            additional_directories,
            read_only_workdir,
            denylist,
        }
    }

    /// Validates and resolves `raw_path` for either a read (`for_write = false`) or write
    /// (`for_write = true`). Rejects anything not explicitly allowlisted.
    pub fn resolve_and_check(
        &self,
        raw_path: &str,
        for_write: bool,
    ) -> Result<PathBuf, (i64, String)> {
        if raw_path.is_empty() {
            return Err((-32602, "path must not be empty".into()));
        }
        if raw_path.contains('\0') {
            return Err((-32602, "path must not contain NUL byte".into()));
        }
        if for_write && self.read_only_workdir {
            return Err((-32001, "write denied: session workdir is read-only".into()));
        }

        let input = Path::new(raw_path);
        let candidate = if input.is_absolute() {
            input.to_path_buf()
        } else {
            self.cwd.join(input)
        };

        let resolved = if for_write {
            resolve_for_write(&candidate)?
        } else {
            fs::canonicalize(&candidate)
                .map_err(|e| (-32002, format!("cannot resolve path `{raw_path}`: {e}")))?
        };

        // Denylist wins even if a denied directory is nested under an allowed root.
        for denied in &self.denylist {
            if let Ok(denied_canon) = resolve_prefix(denied) {
                if resolved.starts_with(&denied_canon) {
                    return Err((
                        -32001,
                        format!(
                            "access denied: path inside protected directory {}",
                            denied.display()
                        ),
                    ));
                }
            }
        }

        // Strict allowlist: must reside inside canonical cwd or additional_directories.
        let mut allowed = false;
        for root in std::iter::once(&self.cwd).chain(self.additional_directories.iter()) {
            if let Ok(root_canon) = fs::canonicalize(root) {
                if resolved.starts_with(&root_canon) {
                    allowed = true;
                    break;
                }
            }
        }
        if !allowed {
            return Err((
                -32001,
                format!("access denied: path `{raw_path}` is outside allowed directories"),
            ));
        }
        Ok(resolved)
    }
}

/// Resolves a path that may not yet exist (for writes) by canonicalizing its nearest existing
/// ancestor and appending strictly normal remaining path components.
fn resolve_for_write(candidate: &Path) -> Result<PathBuf, (i64, String)> {
    // Reject dangling symlinks rather than guessing their target.
    if let Ok(meta) = fs::symlink_metadata(candidate) {
        if meta.file_type().is_symlink() {
            return fs::canonicalize(candidate).map_err(|e| {
                (
                    -32001,
                    format!("cannot resolve symlink `{}`: {e}", candidate.display()),
                )
            });
        }
        return fs::canonicalize(candidate).map_err(|e| {
            (
                -32002,
                format!("cannot resolve path `{}`: {e}", candidate.display()),
            )
        });
    }
    resolve_prefix(candidate)
}

fn resolve_prefix(path: &Path) -> Result<PathBuf, (i64, String)> {
    if path.exists() {
        return fs::canonicalize(path)
            .map_err(|e| (-32002, format!("cannot resolve `{}`: {e}", path.display())));
    }
    let mut existing = path;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Err((
                -32002,
                format!("no existing ancestor for `{}`", path.display()),
            ));
        };
        if name == ".." {
            return Err((
                -32001,
                "path traversal (`..`) in non-existent tail is denied".into(),
            ));
        }
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            return Err((
                -32002,
                format!("no parent directory for `{}`", path.display()),
            ));
        };
        existing = parent;
    }
    let mut base = fs::canonicalize(existing).map_err(|e| {
        (
            -32002,
            format!("cannot resolve ancestor `{}`: {e}", existing.display()),
        )
    })?;
    for part in tail.into_iter().rev() {
        let p = Path::new(&part);
        match p.components().next() {
            Some(Component::Normal(c)) => base.push(c),
            _ => {
                return Err((
                    -32001,
                    format!("invalid path component `{}` in write target", p.display()),
                ));
            }
        }
    }
    Ok(base)
}

/// Filesystem callback job executed on the `"fs-callbacks"` worker pool.
pub struct FsCallbackJob {
    pub id: HostCallId,
    pub req: HostCall,
    pub policy: FsPathPolicy,
    pub mailbox: Arc<DriverMailbox>,
}

enum FsWorkerJob {
    Fs(FsCallbackJob),
    TerminalCreate(Box<crate::host_callbacks::TerminalCreateJob>),
}

/// Isolated worker pool (`FS_CALLBACK_WORKERS = 3`) for agent `fs/*` callbacks and async
/// `terminal/create` validation + spawn (keeping blocking filesystem calls off `out-mux-<k>`).
pub struct FsCallbackPool {
    tx: Option<Sender<FsWorkerJob>>,
    handles: Vec<JoinHandle<()>>,
}

impl FsCallbackPool {
    pub fn spawn(workers: usize) -> std::io::Result<Self> {
        Self::spawn_with_executor(workers, execute_fs_call)
    }

    fn spawn_with_executor<F>(workers: usize, exec: F) -> std::io::Result<Self>
    where
        F: Fn(&HostCall, &FsPathPolicy) -> HostCallResult + Send + Sync + 'static,
    {
        let count = workers.clamp(2, 3);
        let exec = Arc::new(exec);
        let (tx, rx) = bounded::<FsWorkerJob>(WORKER_QUEUE_CAP);
        let mut handles = Vec::with_capacity(count);
        for idx in 0..count {
            let rx_w = rx.clone();
            let exec_w = Arc::clone(&exec);
            let h = thread::Builder::new()
                .name(format!("fs-callbacks-{idx}"))
                .spawn(move || {
                    while let Ok(item) = rx_w.recv() {
                        match item {
                            FsWorkerJob::Fs(job) => {
                                let res = exec_w(&job.req, &job.policy);
                                let reply = HostReply::Fs { id: job.id, res };
                                if let Err(e) = job.mailbox.push_host_reply(reply) {
                                    dwarn!("fs-callbacks", "drop fs reply {:?}: {e}", job.id);
                                }
                            }
                            FsWorkerJob::TerminalCreate(job) => {
                                crate::host_callbacks::run_terminal_create_job(*job);
                            }
                        }
                    }
                })?;
            handles.push(h);
        }
        Ok(Self {
            tx: Some(tx),
            handles,
        })
    }

    /// Non-blocking submission of an `fs/*` callback from `out-mux-<k>`.
    pub fn try_submit(&self, job: FsCallbackJob) -> Result<(), WorkerDispatchError> {
        self.try_submit_item(FsWorkerJob::Fs(job))
    }

    /// Non-blocking submission of a `terminal/create` validation + spawn job from `out-mux-<k>`.
    pub fn try_submit_terminal_create(
        &self,
        job: crate::host_callbacks::TerminalCreateJob,
    ) -> Result<(), WorkerDispatchError> {
        self.try_submit_item(FsWorkerJob::TerminalCreate(Box::new(job)))
    }

    fn try_submit_item(&self, item: FsWorkerJob) -> Result<(), WorkerDispatchError> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(WorkerDispatchError::Closed {
                pool: "fs-callbacks",
            });
        };
        match tx.try_send(item) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(WorkerDispatchError::Full {
                pool: "fs-callbacks",
            }),
            Err(TrySendError::Disconnected(_)) => Err(WorkerDispatchError::Closed {
                pool: "fs-callbacks",
            }),
        }
    }
}

impl Drop for FsCallbackPool {
    fn drop(&mut self) {
        self.tx.take();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

fn execute_fs_call(req: &HostCall, policy: &FsPathPolicy) -> HostCallResult {
    match req {
        HostCall::FsReadTextFile { path, line, limit } => {
            let resolved = match policy.resolve_and_check(path, false) {
                Ok(p) => p,
                Err((code, message)) => return HostCallResult::Err { code, message },
            };
            // Open with O_NONBLOCK and require a regular file so FIFOs/sockets/devices cannot
            // stall fs-callbacks workers for all sessions.
            let file = match protoagent_sys::open_regular_nonblocking(&resolved) {
                Ok(f) => f,
                Err(e) => {
                    return HostCallResult::Err {
                        code: -32002,
                        message: format!("open failed: {e}"),
                    }
                }
            };
            let meta = match file.metadata() {
                Ok(m) => m,
                Err(e) => {
                    return HostCallResult::Err {
                        code: -32002,
                        message: format!("stat failed: {e}"),
                    }
                }
            };
            if meta.len() > MAX_FS_READ_BYTES {
                return HostCallResult::Err {
                    code: -32001,
                    message: format!(
                        "file size {} exceeds maximum {} bytes",
                        meta.len(),
                        MAX_FS_READ_BYTES
                    ),
                };
            }
            let mut buf = Vec::new();
            if let Err(e) = file.take(MAX_FS_READ_BYTES + 1).read_to_end(&mut buf) {
                return HostCallResult::Err {
                    code: -32002,
                    message: format!("read failed: {e}"),
                };
            }
            if buf.len() as u64 > MAX_FS_READ_BYTES {
                return HostCallResult::Err {
                    code: -32001,
                    message: format!("file size exceeds maximum {} bytes", MAX_FS_READ_BYTES),
                };
            }
            let text = match String::from_utf8(buf) {
                Ok(t) => t,
                Err(e) => {
                    return HostCallResult::Err {
                        code: -32002,
                        message: format!("read failed: {e}"),
                    }
                }
            };
            let content = slice_lines(&text, *line, *limit);
            HostCallResult::Ok(json!({ "content": content }))
        }
        HostCall::FsWriteTextFile { path, content } => {
            let resolved = match policy.resolve_and_check(path, true) {
                Ok(p) => p,
                Err((code, message)) => return HostCallResult::Err { code, message },
            };
            let Some(parent) = resolved.parent() else {
                return HostCallResult::Err {
                    code: -32602,
                    message: "write target has no parent directory".into(),
                };
            };
            if let Err(e) = fs::create_dir_all(parent) {
                return HostCallResult::Err {
                    code: -32603,
                    message: format!("create parent dir failed: {e}"),
                };
            }
            let existing_perms = fs::metadata(&resolved).ok().map(|m| m.permissions());
            let seq = FS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = parent.join(format!(".pa-write.tmp.{}.{seq}", std::process::id()));
            let write_res = (|| -> std::io::Result<()> {
                let mut f = fs::File::create(&tmp)?;
                f.write_all(content.as_bytes())?;
                f.flush()?;
                drop(f);
                if let Some(perms) = existing_perms {
                    fs::set_permissions(&tmp, perms)?;
                }
                fs::rename(&tmp, &resolved)?;
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = fs::remove_file(&tmp);
                return HostCallResult::Err {
                    code: -32603,
                    message: format!("write failed: {e}"),
                };
            }
            HostCallResult::Ok(json!({}))
        }
        HostCall::Terminal { .. } => HostCallResult::Err {
            code: -32601,
            message: "terminal callbacks are not enabled yet".into(),
        },
    }
}

fn slice_lines(text: &str, line: Option<u64>, limit: Option<u64>) -> String {
    if line.is_none() && limit.is_none() {
        return text.to_string();
    }
    let start = line.unwrap_or(1).saturating_sub(1) as usize;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if start >= lines.len() {
        return String::new();
    }
    let end = match limit {
        Some(n) => start.saturating_add(n as usize).min(lines.len()),
        None => lines.len(),
    };
    lines[start..end].concat()
}

/// Combined handle owning the isolated `"blob-io"` thread and `"fs-callbacks"` pool.
pub struct FsWorkers {
    pub blob_io: BlobIoWorker,
    pub fs_callbacks: FsCallbackPool,
}

impl FsWorkers {
    pub fn spawn(
        blobs: Arc<BlobStore>,
        active_sessions: Arc<dyn Fn() -> HashSet<String> + Send + Sync>,
    ) -> std::io::Result<Self> {
        Ok(Self {
            blob_io: BlobIoWorker::spawn(blobs, active_sessions)?,
            fs_callbacks: FsCallbackPool::spawn(FS_CALLBACK_WORKERS)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let d =
            std::env::temp_dir().join(format!("pa-fsworkers-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn wait_reply(mb: &DriverMailbox, timeout: Duration) -> HostReply {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(r) = mb.blob_replies.lock().unwrap().pop_front() {
                return r;
            }
            if let Some(r) = mb.host_replies.lock().unwrap().pop_front() {
                return r;
            }
            assert!(Instant::now() < deadline, "timed out waiting for HostReply");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn no_active() -> Arc<dyn Fn() -> HashSet<String> + Send + Sync> {
        Arc::new(HashSet::new)
    }

    #[test]
    fn fs_workers_policy_enforces_allowlist_readonly_and_denylist() {
        let root = temp_dir("policy");
        let cwd = root.join("work");
        let extra = root.join("extra");
        let outside = root.join("outside");
        let denied = cwd.join(".ssh");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&extra).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&denied).unwrap();

        fs::write(cwd.join("ok.txt"), "hello\n").unwrap();
        fs::write(extra.join("shared.txt"), "shared\n").unwrap();
        fs::write(outside.join("secret.txt"), "nope\n").unwrap();
        fs::write(denied.join("id_rsa"), "PRIVATE").unwrap();

        // Symlink inside cwd pointing outside cwd.
        let escape_link = cwd.join("escape");
        std::os::unix::fs::symlink(outside.join("secret.txt"), &escape_link).unwrap();

        let policy = FsPathPolicy {
            cwd: cwd.clone(),
            additional_directories: vec![extra.clone()],
            read_only_workdir: false,
            denylist: vec![denied.clone(), root.join("future_aws")],
        };

        assert!(policy.resolve_and_check("ok.txt", false).is_ok());
        assert!(policy
            .resolve_and_check(extra.join("shared.txt").to_str().unwrap(), false)
            .is_ok());
        assert!(policy.resolve_and_check("new/sub/file.txt", true).is_ok());

        // Traversal outside cwd denied.
        assert!(policy
            .resolve_and_check("../outside/secret.txt", false)
            .is_err());
        assert!(policy
            .resolve_and_check("../outside/new.txt", true)
            .is_err());
        // Symlink escape denied.
        assert!(policy.resolve_and_check("escape", false).is_err());
        // Denylist beats allowlist even inside cwd.
        assert!(policy.resolve_and_check(".ssh/id_rsa", false).is_err());
        assert!(policy
            .resolve_and_check(".ssh/authorized_keys", true)
            .is_err());
        // Non-existent denied directory blocked too.
        let policy_with_aws = FsPathPolicy {
            additional_directories: vec![extra.clone(), root.clone()],
            ..policy.clone()
        };
        assert!(policy_with_aws
            .resolve_and_check(root.join("future_aws/creds").to_str().unwrap(), true)
            .is_err());
        // Empty and NUL paths denied.
        assert!(policy.resolve_and_check("", false).is_err());
        assert!(policy.resolve_and_check("ok.txt\0.png", false).is_err());

        // read_only_workdir denies writes while allowing reads.
        let ro = FsPathPolicy {
            read_only_workdir: true,
            ..policy
        };
        assert!(ro.resolve_and_check("ok.txt", false).is_ok());
        assert!(ro.resolve_and_check("ok.txt", true).is_err());
        assert!(ro.resolve_and_check("new.txt", true).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fs_workers_read_write_and_blob_io_isolation() {
        let root = temp_dir("isolation");
        let logs = root.join("logs");
        let cwd = root.join("work");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&cwd).unwrap();

        let blobs = Arc::new(BlobStore::new(logs));
        let workers = FsWorkers::spawn(Arc::clone(&blobs), no_active()).unwrap();
        let mb = Arc::new(DriverMailbox::new());
        let policy = FsPathPolicy {
            cwd: cwd.clone(),
            additional_directories: vec![],
            read_only_workdir: false,
            denylist: vec![],
        };

        // Write then read with line/limit slicing.
        workers
            .fs_callbacks
            .try_submit(FsCallbackJob {
                id: HostCallId(1),
                req: HostCall::FsWriteTextFile {
                    path: "notes.txt".into(),
                    content: "line1\nline2\nline3\nline4\n".into(),
                },
                policy: policy.clone(),
                mailbox: Arc::clone(&mb),
            })
            .unwrap();
        match wait_reply(&mb, Duration::from_secs(2)) {
            HostReply::Fs {
                id: HostCallId(1),
                res: HostCallResult::Ok(_),
            } => {}
            other => panic!("unexpected write reply: {other:?}"),
        }

        workers
            .fs_callbacks
            .try_submit(FsCallbackJob {
                id: HostCallId(2),
                req: HostCall::FsReadTextFile {
                    path: "notes.txt".into(),
                    line: Some(2),
                    limit: Some(2),
                },
                policy: policy.clone(),
                mailbox: Arc::clone(&mb),
            })
            .unwrap();
        match wait_reply(&mb, Duration::from_secs(2)) {
            HostReply::Fs {
                id: HostCallId(2),
                res: HostCallResult::Ok(val),
            } => assert_eq!(val["content"], "line2\nline3\n"),
            other => panic!("unexpected read reply: {other:?}"),
        }

        // Dedicated blob-io persists off-shard and returns BlobPersisted.
        let payload = vec![b'z'; 1024];
        workers
            .blob_io
            .try_submit(BlobSpillJob {
                session: "s1".into(),
                spill_id: SpillId(99),
                mime: "text/plain".into(),
                preview: "zzz".into(),
                bytes: payload.clone(),
                mailbox: Arc::clone(&mb),
            })
            .unwrap();
        match wait_reply(&mb, Duration::from_secs(2)) {
            HostReply::BlobPersisted {
                spill_id: SpillId(99),
                blob,
            } => {
                assert_eq!(blob.bytes, 1024);
                assert_eq!(blob.preview, "zzz");
                assert!(blobs.get("s1", &blob.sha256, 0, 1024).is_ok());
            }
            other => panic!("unexpected blob reply: {other:?}"),
        }

        // Invalid session name fails cleanly with BlobFailed.
        workers
            .blob_io
            .try_submit(BlobSpillJob {
                session: "../bad".into(),
                spill_id: SpillId(100),
                mime: "text/plain".into(),
                preview: "x".into(),
                bytes: b"x".to_vec(),
                mailbox: Arc::clone(&mb),
            })
            .unwrap();
        match wait_reply(&mb, Duration::from_secs(2)) {
            HostReply::BlobFailed {
                spill_id: SpillId(100),
                reason,
            } => assert!(reason.contains("invalid session"), "reason: {reason}"),
            other => panic!("unexpected blob error reply: {other:?}"),
        }

        drop(workers);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fs_workers_fifo_read_fails_fast_and_write_preserves_mode() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("fifo_and_mode");
        let logs = root.join("logs");
        let cwd = root.join("work");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&cwd).unwrap();

        let fifo = cwd.join("stall.fifo");
        let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: c_fifo is a valid NUL-terminated path with no interior NULs.
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed");

        let script = cwd.join("run.sh");
        fs::write(&script, "#!/bin/sh\necho old\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let blobs = Arc::new(BlobStore::new(logs));
        let workers = FsWorkers::spawn(blobs, no_active()).unwrap();
        let policy = FsPathPolicy {
            cwd: cwd.clone(),
            additional_directories: vec![],
            read_only_workdir: false,
            denylist: vec![],
        };
        let mb = Arc::new(DriverMailbox::new());

        // FIFO read must fail promptly instead of stalling fs-callbacks threads.
        let start = Instant::now();
        workers
            .fs_callbacks
            .try_submit(FsCallbackJob {
                id: HostCallId(1),
                req: HostCall::FsReadTextFile {
                    path: "stall.fifo".into(),
                    line: None,
                    limit: None,
                },
                policy: policy.clone(),
                mailbox: Arc::clone(&mb),
            })
            .unwrap();
        match wait_reply(&mb, Duration::from_secs(2)) {
            HostReply::Fs {
                id: HostCallId(1),
                res: HostCallResult::Err { .. },
            } => {}
            other => panic!("expected error reading FIFO, got {other:?}"),
        }
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "FIFO read blocked too long"
        );

        // Overwriting an existing executable must preserve its 0755 mode.
        workers
            .fs_callbacks
            .try_submit(FsCallbackJob {
                id: HostCallId(2),
                req: HostCall::FsWriteTextFile {
                    path: "run.sh".into(),
                    content: "#!/bin/sh\necho new\n".into(),
                },
                policy,
                mailbox: Arc::clone(&mb),
            })
            .unwrap();
        match wait_reply(&mb, Duration::from_secs(2)) {
            HostReply::Fs {
                id: HostCallId(2),
                res: HostCallResult::Ok(_),
            } => {}
            other => panic!("unexpected write reply: {other:?}"),
        }
        let mode = fs::metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "fs write must preserve existing file mode");

        drop(workers);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fs_workers_blob_io_unblocked_when_fs_callbacks_pool_is_stalled() {
        let root = temp_dir("stalled_pool");
        let logs = root.join("logs");
        let cwd = root.join("work");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&cwd).unwrap();

        let (release_tx, release_rx) = bounded::<()>(FS_CALLBACK_WORKERS);
        let entered = Arc::new(AtomicUsize::new(0));
        let entered_w = Arc::clone(&entered);
        let pool = FsCallbackPool::spawn_with_executor(FS_CALLBACK_WORKERS, move |_req, _pol| {
            entered_w.fetch_add(1, Ordering::Release);
            let _ = release_rx.recv();
            HostCallResult::Ok(json!({}))
        })
        .unwrap();

        let blobs = Arc::new(BlobStore::new(logs));
        let blob_io = BlobIoWorker::spawn(blobs, no_active()).unwrap();
        let policy = FsPathPolicy {
            cwd,
            additional_directories: vec![],
            read_only_workdir: false,
            denylist: vec![],
        };
        let fs_mb = Arc::new(DriverMailbox::new());
        for i in 0..FS_CALLBACK_WORKERS {
            pool.try_submit(FsCallbackJob {
                id: HostCallId(i as u64 + 1),
                req: HostCall::FsReadTextFile {
                    path: "x".into(),
                    line: None,
                    limit: None,
                },
                policy: policy.clone(),
                mailbox: Arc::clone(&fs_mb),
            })
            .unwrap();
        }
        let wait_entered = Instant::now() + Duration::from_secs(2);
        while entered.load(Ordering::Acquire) < FS_CALLBACK_WORKERS {
            assert!(Instant::now() < wait_entered, "workers never parked");
            thread::sleep(Duration::from_millis(2));
        }

        let blob_mb = Arc::new(DriverMailbox::new());
        blob_io
            .try_submit(BlobSpillJob {
                session: "iso".into(),
                spill_id: SpillId(7),
                mime: "text/plain".into(),
                preview: "fast".into(),
                bytes: b"fast-path".to_vec(),
                mailbox: Arc::clone(&blob_mb),
            })
            .unwrap();
        let start = Instant::now();
        match wait_reply(&blob_mb, Duration::from_secs(2)) {
            HostReply::BlobPersisted {
                spill_id: SpillId(7),
                ..
            } => {}
            other => panic!("unexpected reply: {other:?}"),
        }
        assert!(start.elapsed() < Duration::from_millis(500));

        for _ in 0..FS_CALLBACK_WORKERS {
            let _ = release_tx.send(());
        }
        drop(pool);
        drop(blob_io);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fs_workers_blob_spill_runs_live_gc_and_pins_active_sessions() {
        let root = temp_dir("live_gc");
        let logs = root.join("logs");
        fs::create_dir_all(&logs).unwrap();

        let blobs = Arc::new(BlobStore::with_cap(logs, 1024));
        // Seed one stopped session and one running session (exceeding 1024 byte cap).
        let _ = blobs
            .put_bytes_with_preview("stopped", "text/plain", &vec![b'a'; 600], None)
            .unwrap();
        let _ = blobs
            .put_bytes_with_preview("running", "text/plain", &vec![b'b'; 600], None)
            .unwrap();

        let active_set: Arc<std::sync::Mutex<HashSet<String>>> = Arc::new(std::sync::Mutex::new(
            HashSet::from(["running".to_string()]),
        ));
        let active_cb = Arc::clone(&active_set);
        let workers = FsWorkers::spawn(
            Arc::clone(&blobs),
            Arc::new(move || active_cb.lock().unwrap().clone()),
        )
        .unwrap();

        let mb = Arc::new(DriverMailbox::new());
        workers
            .blob_io
            .try_submit(BlobSpillJob {
                session: "running".into(),
                spill_id: SpillId(42),
                mime: "text/plain".into(),
                preview: "c".into(),
                bytes: vec![b'c'; 200],
                mailbox: Arc::clone(&mb),
            })
            .unwrap();
        match wait_reply(&mb, Duration::from_secs(2)) {
            HostReply::BlobPersisted {
                spill_id: SpillId(42),
                ..
            } => {}
            other => panic!("unexpected reply: {other:?}"),
        }

        // Stopped session evicted by live GC during spill; running session stayed pinned.
        assert!(
            !blobs.session_dir("stopped").unwrap().exists(),
            "stopped session blobs must be evicted by spill GC"
        );
        assert!(
            blobs.session_dir("running").unwrap().exists(),
            "running session blobs must stay pinned"
        );

        drop(workers);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn blob_io_flush_pending_waits_for_queued_wire_flush_jobs() {
        let root = temp_dir("flush_pending");
        let logs = root.join("logs");
        fs::create_dir_all(&logs).unwrap();
        let blobs = Arc::new(BlobStore::new(logs.clone()));
        let workers = FsWorkers::spawn(blobs, no_active()).unwrap();
        let wire_path = logs.join("s1.wire.jsonl");

        for i in 0..8u32 {
            workers
                .blob_io
                .try_submit_wire_flush(WireFlushJob {
                    path: wire_path.clone(),
                    chunk: format!("{{\"seq\":{i}}}\n").into_bytes(),
                    disk_max_bytes: 1024 * 1024,
                    done: Vec::new(),
                })
                .unwrap();
        }
        assert!(
            workers.blob_io.flush_pending(Duration::from_secs(2)),
            "flush_pending must wait for queued WireFlushJobs"
        );
        let content = fs::read_to_string(&wire_path).unwrap();
        assert_eq!(content.lines().count(), 8);
        assert!(content.contains("\"seq\":7"));

        drop(workers);
        let _ = fs::remove_dir_all(&root);
    }
}
