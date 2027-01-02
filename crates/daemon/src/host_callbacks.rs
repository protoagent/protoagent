//! Non-blocking ACP `terminal/{create,output,wait_for_exit,kill,release}` host callbacks.
//!
//! Each session owns a lazy [`TerminalManager`] directly inside its `out-mux-<k>` shard-owned
//! [`crate::driver_runtime::DriverRuntime`] (zero per-terminal threads, zero `tokio`, zero
//! `#[cfg(target_os)]`). Terminal children spawn via [`protoagent_sys::sandbox::SandboxedCommand`]
//! (or secret-stripped direct exec when no OS sandbox is configured and `read_only_workdir` is
//! `false`) with `setpgid(0, 0)` so process groups terminate cleanly. Children are NOT spawned
//! via `protoagent_sys::spawn_own` — the daemon's single unified `reaper` thread reaps them into
//! `ExitsState` and wakes the owning `out-mux-<k>` shard via [`Registry::watch_exit`].

use crate::driver_runtime::DriverMailbox;
use crate::fs_workers::{FsPathPolicy, FsWorkers};
use crate::registry::Registry;
use nix::errno::Errno;
use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;
use protoagent_core::driver::{HostCallId, HostCallResult};
use protoagent_sys::sandbox::{wrap_exec_command_in, SandboxPolicy, SandboxedCommand};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::fd::BorrowedFd;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Maximum concurrent active terminals allowed per session.
pub const MAX_TERMINALS_PER_SESSION: usize = 8;
/// Maximum retained output bytes per terminal (4 MiB ring buffer).
pub const MAX_TERMINAL_OUTPUT_BYTES: usize = 4 << 20;
/// Maximum concurrent `terminal/wait_for_exit` waiters per session (reserving the other 16 slots
/// of `MAX_INFLIGHT_HOST_CALLS = 32` for `fs/*` callbacks).
pub const MAX_TERMINAL_WAITERS_PER_SESSION: usize = 16;
/// Grace period between `SIGTERM` and `SIGKILL` escalation on `terminal/kill`.
pub const TERMINAL_KILL_GRACE: Duration = Duration::from_millis(250);

const TERMINAL_READ_BUF: usize = 8192;
const TERMINAL_READ_BUDGET: usize = 64 * 1024;
const MAX_TERMINAL_COMMAND_BYTES: usize = 4096;
const MAX_TERMINAL_ARGS: usize = 256;
const MAX_TERMINAL_ARGS_BYTES: usize = 64 * 1024;
const MAX_TERMINAL_ENV_ENTRIES: usize = 64;
const MAX_TERMINAL_ENV_KEY_BYTES: usize = 128;
const MAX_TERMINAL_ENV_VAL_BYTES: usize = 8 * 1024;

const BLOCKED_CALLER_ENV_PREFIXES: &[&str] = &["PROTOAGENT_", "LD_", "DYLD_"];
const BLOCKED_CALLER_ENV_EXACT: &[&str] = &[
    "PATH",
    "HOME",
    "SHELL",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "BASH_ENV",
    "ENV",
    "IFS",
    "CDPATH",
    "PROMPT_COMMAND",
    "SHELLOPTS",
    "BASHOPTS",
    "ZDOTDIR",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GPG_AGENT_INFO",
    "DOCKER_HOST",
    "KUBECONFIG",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];
const BLOCKED_CALLER_ENV_SUBSTRINGS: &[&str] = &[
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "API_KEY",
    "APIKEY",
    "PRIVATE_KEY",
    "CREDENTIAL",
    "AUTH",
];
const STRIPPED_HOST_ENV_EXACT: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "CLAUDE_CONFIG_DIR",
    "XDG_RUNTIME_DIR",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "SSH_AUTH_SOCK",
];
const STRIPPED_HOST_ENV_SUBSTRINGS: &[&str] = &[
    "API_KEY",
    "APIKEY",
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
];

/// ACP `TerminalExitStatus` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalExitStatus {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
}

impl TerminalExitStatus {
    /// Converts the reaper's wait code (non-negative exit code, negative `-sig`) to ACP wire form.
    pub fn from_wait_code(code: i32) -> Self {
        if code < 0 {
            let sig_num = code.saturating_neg();
            let signal = Signal::try_from(sig_num)
                .map(|s| s.as_str().to_string())
                .unwrap_or_else(|_| format!("SIG{sig_num}"));
            Self {
                exit_code: None,
                signal: Some(signal),
            }
        } else {
            Self {
                exit_code: Some(code),
                signal: None,
            }
        }
    }

    /// Serializes `{ "exitCode": ..., "signal": ... }` for `terminal/output` and
    /// `terminal/wait_for_exit`.
    pub fn to_json(&self) -> Value {
        json!({
            "exitCode": self.exit_code,
            "signal": self.signal,
        })
    }
}

/// Bounded ring buffer retaining the newest `limit` bytes (at most 4 MiB) of terminal output.
#[derive(Debug)]
pub struct TerminalOutputRing {
    buf: VecDeque<u8>,
    limit: usize,
    truncated: bool,
}

impl TerminalOutputRing {
    pub fn new(limit: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            limit: limit.min(MAX_TERMINAL_OUTPUT_BYTES),
            truncated: false,
        }
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Appends `data`, evicting oldest bytes when exceeding `limit` and advancing past up to 3
    /// leading UTF-8 continuation bytes so truncated output starts on a character boundary.
    pub fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if self.limit == 0 {
            self.truncated = true;
            return;
        }
        let dropped;
        if data.len() >= self.limit {
            dropped = data.len() > self.limit || !self.buf.is_empty();
            let slice = &data[data.len() - self.limit..];
            self.buf.clear();
            self.buf.extend(slice.iter().copied());
        } else {
            let needed = self.buf.len().saturating_add(data.len());
            if needed > self.limit {
                dropped = true;
                self.buf.drain(..needed - self.limit);
            } else {
                dropped = false;
            }
            self.buf.extend(data.iter().copied());
        }
        if dropped {
            self.truncated = true;
            let mut skip = 0;
            while skip < 3 && skip < self.buf.len() && (self.buf[skip] & 0b1100_0000) == 0b1000_0000
            {
                skip += 1;
            }
            if skip > 0 {
                self.buf.drain(..skip);
            }
        }
    }

    pub fn as_string(&self) -> String {
        let (a, b) = self.buf.as_slices();
        let mut bytes = Vec::with_capacity(a.len() + b.len());
        bytes.extend_from_slice(a);
        bytes.extend_from_slice(b);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn json_escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

/// Trims leading characters from `s` on UTF-8 boundaries so the JSON-escaped string body
/// (excluding outer quotes) fits within `max_json_bytes`.
pub fn truncate_tail_for_json(s: String, max_json_bytes: usize) -> (String, bool) {
    if s.is_empty() {
        return (s, false);
    }
    if s.len().saturating_mul(6) <= max_json_bytes {
        return (s, false);
    }
    let mut total = 0usize;
    for (idx, ch) in s.char_indices().rev() {
        let clen = json_escaped_char_len(ch);
        if total.saturating_add(clen) > max_json_bytes {
            return (s[idx + ch.len_utf8()..].to_string(), true);
        }
        total += clen;
    }
    (s, false)
}

/// Immediate and waiter replies returned by [`TerminalManager::handle_call`].
#[derive(Debug, Default)]
pub struct TerminalDispatchResult {
    pub immediate: Option<HostCallResult>,
    pub resolved_waiters: Vec<(HostCallId, HostCallResult)>,
}

/// Spawned terminal process transferred from `"fs-callbacks"` to `out-mux-<k>`.
///
/// If dropped while `armed` is `true` (e.g. session shutdown or full `terminal_creates` queue),
/// terminates any live process group (unless already confirmed dead) and removes the exit waker.
pub struct SpawnedTerminal {
    key: u64,
    pid: i32,
    pgid: i32,
    pipe: Option<fs::File>,
    output_byte_limit: usize,
    exit_status: Option<TerminalExitStatus>,
    watching_exit: bool,
    pgid_dead: bool,
    reg: Registry,
    armed: bool,
}

impl Drop for SpawnedTerminal {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.pgid > 0 && !self.pgid_dead && pgid_probe_alive(self.pgid) {
            let _ = killpg(Pid::from_raw(self.pgid), Signal::SIGKILL);
        }
        self.pipe = None;
        if self.watching_exit {
            self.reg.unwatch_exit(self.pid);
            self.watching_exit = false;
        }
    }
}

/// Completed result of an async `terminal/create` job executed on `"fs-callbacks"`.
pub struct TerminalCreateOutcome {
    pub id: HostCallId,
    pub result: Result<SpawnedTerminal, (i64, String)>,
}

/// Blocking validation + spawn job executed on the `"fs-callbacks"` worker pool so `out-mux-<k>`
/// never runs filesystem syscalls (`canonicalize`, `is_dir`, `exists`, `bwrap` lookup, `spawn`).
pub struct TerminalCreateJob {
    pub id: HostCallId,
    pub terminal_key: u64,
    pub params: Value,
    pub fs_policy: FsPathPolicy,
    pub sandbox_policy: Option<SandboxPolicy>,
    pub reg: Registry,
    pub mailbox: Arc<DriverMailbox>,
    pub cancel: Arc<AtomicBool>,
}

fn pgid_probe_alive(pgid: i32) -> bool {
    if pgid <= 0 {
        return false;
    }
    match killpg(Pid::from_raw(pgid), None) {
        Ok(()) | Err(Errno::EPERM) => true,
        Err(Errno::ESRCH) | Err(_) => false,
    }
}

/// Executes a [`TerminalCreateJob`] on a `"fs-callbacks"` worker thread, honoring cooperative
/// cancellation before validation, before `spawn`, immediately after `spawn`, and before enqueue.
pub(crate) fn run_terminal_create_job(job: TerminalCreateJob) {
    if job.cancel.load(Ordering::Acquire) {
        return;
    }

    let validated = match validate_create_params(&job.params, &job.fs_policy) {
        Ok(v) => v,
        Err(err) => {
            if !job.cancel.load(Ordering::Acquire) {
                let _ = job.mailbox.push_terminal_create(TerminalCreateOutcome {
                    id: job.id,
                    result: Err(err),
                });
            }
            return;
        }
    };

    if job.cancel.load(Ordering::Acquire) {
        return;
    }

    let boxed = match build_terminal_sandboxed_command(
        &job.fs_policy,
        job.sandbox_policy.as_ref(),
        &validated.cwd,
        &validated.command,
        &validated.args,
        &validated.env,
    ) {
        Ok(cmd) => cmd,
        Err(err) => {
            if !job.cancel.load(Ordering::Acquire) {
                let _ = job.mailbox.push_terminal_create(TerminalCreateOutcome {
                    id: job.id,
                    result: Err(err),
                });
            }
            return;
        }
    };

    let (read_pipe, write_pipe) = match io::pipe() {
        Ok(p) => p,
        Err(e) => {
            if !job.cancel.load(Ordering::Acquire) {
                let _ = job.mailbox.push_terminal_create(TerminalCreateOutcome {
                    id: job.id,
                    result: Err((-32603, format!("create terminal pipe failed: {e}"))),
                });
            }
            return;
        }
    };
    if let Err(e) = crate::pty::set_nonblocking(&read_pipe) {
        if !job.cancel.load(Ordering::Acquire) {
            let _ = job.mailbox.push_terminal_create(TerminalCreateOutcome {
                id: job.id,
                result: Err((
                    -32603,
                    format!("set terminal pipe non-blocking failed: {e}"),
                )),
            });
        }
        return;
    }
    let stderr_pipe = match write_pipe.try_clone() {
        Ok(p) => p,
        Err(e) => {
            if !job.cancel.load(Ordering::Acquire) {
                let _ = job.mailbox.push_terminal_create(TerminalCreateOutcome {
                    id: job.id,
                    result: Err((-32603, format!("clone terminal pipe failed: {e}"))),
                });
            }
            return;
        }
    };

    let mut cmd = Command::new(&boxed.program);
    cmd.args(&boxed.args)
        .current_dir(&validated.cwd)
        .env_clear()
        .envs(boxed.env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(write_pipe))
        .stderr(Stdio::from(stderr_pipe));
    // SAFETY: `setpgid(0, 0)` is async-signal-safe and runs between `fork` and `exec` without
    // touching any shared state, placing the terminal command in its own process group.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setpgid(Pid::from_raw(0), Pid::from_raw(0)).map_err(io::Error::from)
        });
    }

    if job.cancel.load(Ordering::Acquire) {
        return;
    }

    // Do NOT use `protoagent_sys::spawn_own`: `watchdog.rs` skips `spawn_own` children,
    // which would cause zombies or blocking waits. Dropping `Child` leaves reaping to the
    // daemon's single unified `reaper` thread.
    let spawned_at = Instant::now();
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if !job.cancel.load(Ordering::Acquire) {
                let _ = job.mailbox.push_terminal_create(TerminalCreateOutcome {
                    id: job.id,
                    result: Err((-32603, format!("spawn terminal command failed: {e}"))),
                });
            }
            return;
        }
    };
    let pid = child.id() as i32;
    drop(child);

    if job.cancel.load(Ordering::Acquire) {
        let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        drop(read_pipe);
        return;
    }

    let mb_wake = Arc::clone(&job.mailbox);
    let immediate_exit = job.reg.watch_exit(
        pid,
        spawned_at,
        Arc::new(move || {
            mb_wake.wake();
        }),
    );
    let (exit_status, watching_exit) = match immediate_exit {
        Some(code) => (Some(TerminalExitStatus::from_wait_code(code)), false),
        None => (None, true),
    };
    let pgid_dead = exit_status.is_some() && !pgid_probe_alive(pid);

    let read_file = fs::File::from(std::os::fd::OwnedFd::from(read_pipe));
    let spawned = SpawnedTerminal {
        key: job.terminal_key,
        pid,
        pgid: pid,
        pipe: Some(read_file),
        output_byte_limit: validated.output_byte_limit,
        exit_status,
        watching_exit,
        pgid_dead,
        reg: job.reg.clone(),
        armed: true,
    };

    if job.cancel.load(Ordering::Acquire) {
        // `SpawnedTerminal::drop` kills any live process group and unwatches `pid`.
        return;
    }

    let _ = job.mailbox.push_terminal_create(TerminalCreateOutcome {
        id: job.id,
        result: Ok(spawned),
    });
}

struct TerminalEntry {
    key: u64,
    pid: i32,
    pgid: i32,
    pipe: Option<fs::File>,
    output: TerminalOutputRing,
    exit_status: Option<TerminalExitStatus>,
    waiters: Vec<HostCallId>,
    force_kill_at: Option<Instant>,
    watching_exit: bool,
    pgid_dead: bool,
}

impl TerminalEntry {
    fn drain_pipe_nonblocking(&mut self, mut budget: usize) {
        let mut scratch = [0u8; TERMINAL_READ_BUF];
        let mut eof = false;
        if let Some(pipe) = self.pipe.as_mut() {
            while budget > 0 {
                let len = scratch.len().min(budget);
                match pipe.read(&mut scratch[..len]) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        self.output.push(&scratch[..n]);
                        budget -= n;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
        }
        if eof {
            self.pipe = None;
        }
    }

    fn pgid_alive(&mut self) -> bool {
        if self.pgid <= 0 || self.pgid_dead {
            return false;
        }
        match killpg(Pid::from_raw(self.pgid), None) {
            Ok(()) | Err(Errno::EPERM) => true,
            Err(Errno::ESRCH) => {
                if self.exit_status.is_some() {
                    self.pgid_dead = true;
                }
                false
            }
            Err(_) => false,
        }
    }

    fn signal_group_if_alive(&mut self, sig: Signal) -> bool {
        if self.pgid <= 0 || self.pgid_dead {
            return false;
        }
        match killpg(Pid::from_raw(self.pgid), sig) {
            Ok(()) => true,
            Err(Errno::ESRCH) => {
                if self.exit_status.is_some() {
                    self.pgid_dead = true;
                }
                false
            }
            Err(_) => false,
        }
    }

    fn record_reaped_exit(
        &mut self,
        code: i32,
        reg: &Registry,
        drain_pipe: bool,
    ) -> Vec<(HostCallId, HostCallResult)> {
        if drain_pipe {
            self.drain_pipe_nonblocking(MAX_TERMINAL_OUTPUT_BYTES);
        }
        let status = TerminalExitStatus::from_wait_code(code);
        self.exit_status = Some(status.clone());
        if self.watching_exit {
            reg.unwatch_exit(self.pid);
            self.watching_exit = false;
        }
        // Probe immediately so an already-reaped group latches `pgid_dead = true` before the OS
        // can recycle the PGID, while leaving live descendants on `/dev/null` eligible for kill.
        if !self.pgid_alive() {
            self.force_kill_at = None;
        }
        self.take_waiters_with(&status)
    }

    fn take_waiters_with(
        &mut self,
        status: &TerminalExitStatus,
    ) -> Vec<(HostCallId, HostCallResult)> {
        let payload = status.to_json();
        self.waiters
            .drain(..)
            .map(|id| (id, HostCallResult::Ok(payload.clone())))
            .collect()
    }
}

/// Bounded per-session manager for ACP `terminal/*` host callbacks.
pub struct TerminalManager {
    fs_policy: FsPathPolicy,
    sandbox_policy: Option<SandboxPolicy>,
    next_id: u64,
    terminals: HashMap<String, TerminalEntry>,
    key_to_id: HashMap<u64, String>,
    in_flight_creates: HashSet<HostCallId>,
    cancel: Arc<AtomicBool>,
    reg_cleanup: Option<Registry>,
    shutdown: bool,
}

impl TerminalManager {
    pub fn new(fs_policy: FsPathPolicy, sandbox_policy: Option<SandboxPolicy>) -> Self {
        Self {
            fs_policy,
            sandbox_policy,
            next_id: 1,
            terminals: HashMap::new(),
            key_to_id: HashMap::new(),
            in_flight_creates: HashSet::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            reg_cleanup: None,
            shutdown: false,
        }
    }

    #[cfg(test)]
    pub fn active_len(&self) -> usize {
        self.terminals.len()
    }

    #[cfg(test)]
    pub fn in_flight_creates_len(&self) -> usize {
        self.in_flight_creates.len()
    }

    #[cfg(test)]
    pub fn terminal_pid(&self, terminal_id: &str) -> Option<i32> {
        self.terminals.get(terminal_id).map(|e| e.pid)
    }

    /// Yields `(key, borrowed_fd)` for every active terminal pipe to poll on `out-mux-<k>`.
    pub fn poll_fds(&self) -> impl Iterator<Item = (u64, BorrowedFd<'_>)> + '_ {
        self.terminals.values().filter_map(|e| {
            use std::os::fd::AsFd;
            e.pipe.as_ref().map(|f| (e.key, f.as_fd()))
        })
    }

    /// Returns `true` when any terminal has a pending `SIGKILL` escalation timer or closed pipe
    /// awaiting its reaper exit code.
    pub fn has_pending_timers(&self) -> bool {
        self.terminals
            .values()
            .any(|e| e.force_kill_at.is_some() || (e.pipe.is_none() && e.exit_status.is_none()))
    }

    /// Reads up to [`TERMINAL_READ_BUDGET`] bytes from the terminal pipe identified by `key`.
    pub fn on_pipe_ready(&mut self, key: u64) {
        let Some(tid) = self.key_to_id.get(&key).cloned() else {
            return;
        };
        if let Some(entry) = self.terminals.get_mut(&tid) {
            entry.drain_pipe_nonblocking(TERMINAL_READ_BUDGET);
            if entry.exit_status.is_some() && !entry.pgid_alive() {
                entry.force_kill_at = None;
            }
        }
    }

    /// Dispatches one ACP `terminal/*` host callback without blocking `out-mux-<k>`.
    pub fn handle_call(
        &mut self,
        id: HostCallId,
        method: &str,
        params: &Value,
        reg: &Registry,
        mailbox: &Arc<DriverMailbox>,
        fs_workers: Option<&FsWorkers>,
    ) -> TerminalDispatchResult {
        self.reg_cleanup = Some(reg.clone());
        if self.shutdown {
            return TerminalDispatchResult {
                immediate: Some(HostCallResult::Err {
                    code: -32001,
                    message: "session is shutting down".into(),
                }),
                resolved_waiters: Vec::new(),
            };
        }
        if let Some(sid) = params.get("sessionId") {
            if !sid.is_string() {
                return TerminalDispatchResult {
                    immediate: Some(HostCallResult::Err {
                        code: -32602,
                        message: "sessionId must be a string".into(),
                    }),
                    resolved_waiters: Vec::new(),
                };
            }
        }
        match method {
            "terminal/create" => self.handle_create(id, params, reg, mailbox, fs_workers),
            "terminal/output" => self.handle_output(params, reg),
            "terminal/wait_for_exit" => self.handle_wait_for_exit(id, params, reg),
            "terminal/kill" => self.handle_kill(params, reg),
            "terminal/release" => self.handle_release(params, reg),
            _ => TerminalDispatchResult {
                immediate: Some(HostCallResult::Err {
                    code: -32601,
                    message: format!("unsupported terminal method `{method}`"),
                }),
                resolved_waiters: Vec::new(),
            },
        }
    }

    /// Integrates a completed async `terminal/create` outcome from `"fs-callbacks"` on
    /// `out-mux-<k>`. Returns `None` if the session has already shut down (dropping any
    /// `SpawnedTerminal` so its process group is killed and unwatched).
    pub fn complete_create(
        &mut self,
        outcome: TerminalCreateOutcome,
        reg: &Registry,
    ) -> Option<(HostCallId, HostCallResult)> {
        self.reg_cleanup = Some(reg.clone());
        self.in_flight_creates.remove(&outcome.id);
        if self.shutdown {
            drop(outcome);
            return None;
        }
        match outcome.result {
            Ok(mut spawned) => {
                spawned.armed = false;
                let key = spawned.key;
                let terminal_id = format!("term-{key}");
                let mut entry = TerminalEntry {
                    key,
                    pid: spawned.pid,
                    pgid: spawned.pgid,
                    pipe: spawned.pipe.take(),
                    output: TerminalOutputRing::new(spawned.output_byte_limit),
                    exit_status: spawned.exit_status.take(),
                    waiters: Vec::new(),
                    force_kill_at: None,
                    watching_exit: spawned.watching_exit,
                    pgid_dead: spawned.pgid_dead,
                };
                if entry.exit_status.is_some() {
                    let _ = entry.pgid_alive();
                }
                self.key_to_id.insert(key, terminal_id.clone());
                self.terminals.insert(terminal_id.clone(), entry);
                Some((
                    outcome.id,
                    HostCallResult::Ok(json!({ "terminalId": terminal_id })),
                ))
            }
            Err((code, message)) => Some((outcome.id, HostCallResult::Err { code, message })),
        }
    }

    /// Checks `ExitsState` for newly exited terminals and escalates expired `terminal/kill` timers.
    pub fn poll_exits(
        &mut self,
        reg: &Registry,
        now: Instant,
    ) -> Vec<(HostCallId, HostCallResult)> {
        let mut resolved = Vec::new();
        for entry in self.terminals.values_mut() {
            if entry.exit_status.is_none() {
                if let Some(code) = reg.try_exit(entry.pid) {
                    resolved.extend(entry.record_reaped_exit(code, reg, true));
                }
            }
            if let Some(deadline) = entry.force_kill_at {
                if !entry.pgid_alive() {
                    entry.force_kill_at = None;
                } else if now >= deadline {
                    let _ = entry.signal_group_if_alive(Signal::SIGKILL);
                    entry.force_kill_at = None;
                }
            }
        }
        resolved
    }

    /// Terminates all active terminal process groups, cancels in-flight creates, closes pipes,
    /// unwatches PIDs, and resolves any pending `terminal/wait_for_exit` waiters during shutdown.
    pub fn shutdown_all(&mut self, reg: &Registry) -> Vec<(HostCallId, HostCallResult)> {
        self.shutdown = true;
        self.cancel.store(true, Ordering::Release);
        self.in_flight_creates.clear();
        let mut resolved = Vec::new();
        let entries: Vec<TerminalEntry> = self.terminals.drain().map(|(_, e)| e).collect();
        self.key_to_id.clear();
        for mut entry in entries {
            if entry.exit_status.is_none() {
                if let Some(code) = reg.try_exit(entry.pid) {
                    resolved.extend(entry.record_reaped_exit(code, reg, false));
                }
            } else {
                let _ = entry.pgid_alive();
            }
            let _ = entry.signal_group_if_alive(Signal::SIGKILL);
            entry.pgid_dead = true;
            entry.pipe = None;
            if entry.watching_exit {
                reg.unwatch_exit(entry.pid);
                entry.watching_exit = false;
            }
            let status = entry.exit_status.clone().unwrap_or(TerminalExitStatus {
                exit_code: None,
                signal: Some("SIGKILL".into()),
            });
            resolved.extend(entry.take_waiters_with(&status));
        }
        resolved
    }

    fn handle_create(
        &mut self,
        id: HostCallId,
        params: &Value,
        reg: &Registry,
        mailbox: &Arc<DriverMailbox>,
        fs_workers: Option<&FsWorkers>,
    ) -> TerminalDispatchResult {
        if self
            .terminals
            .len()
            .saturating_add(self.in_flight_creates.len())
            >= MAX_TERMINALS_PER_SESSION
        {
            return TerminalDispatchResult {
                immediate: Some(HostCallResult::Err {
                    code: -32001,
                    message: format!(
                        "maximum concurrent terminals ({MAX_TERMINALS_PER_SESSION}) reached"
                    ),
                }),
                resolved_waiters: Vec::new(),
            };
        }
        if self.in_flight_creates.contains(&id) {
            return TerminalDispatchResult {
                immediate: Some(HostCallResult::Err {
                    code: -32602,
                    message: "duplicate in-flight terminal/create request id".into(),
                }),
                resolved_waiters: Vec::new(),
            };
        }
        let Some(workers) = fs_workers else {
            return TerminalDispatchResult {
                immediate: Some(HostCallResult::Err {
                    code: -32603,
                    message: "fs-callbacks worker pool is not configured".into(),
                }),
                resolved_waiters: Vec::new(),
            };
        };

        let key = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let job = TerminalCreateJob {
            id,
            terminal_key: key,
            params: params.clone(),
            fs_policy: self.fs_policy.clone(),
            sandbox_policy: self.sandbox_policy.clone(),
            reg: reg.clone(),
            mailbox: Arc::clone(mailbox),
            cancel: Arc::clone(&self.cancel),
        };
        match workers.fs_callbacks.try_submit_terminal_create(job) {
            Ok(()) => {
                self.in_flight_creates.insert(id);
                TerminalDispatchResult::default()
            }
            Err(e) => TerminalDispatchResult {
                immediate: Some(HostCallResult::Err {
                    code: -32603,
                    message: e.to_string(),
                }),
                resolved_waiters: Vec::new(),
            },
        }
    }

    fn handle_output(&mut self, params: &Value, reg: &Registry) -> TerminalDispatchResult {
        let tid = match require_terminal_id(params) {
            Ok(id) => id,
            Err(err) => {
                return TerminalDispatchResult {
                    immediate: Some(err),
                    resolved_waiters: Vec::new(),
                };
            }
        };
        let Some(entry) = self.terminals.get_mut(tid) else {
            return TerminalDispatchResult {
                immediate: Some(unknown_terminal_err(tid)),
                resolved_waiters: Vec::new(),
            };
        };
        let mut resolved = Vec::new();
        if entry.exit_status.is_none() {
            if let Some(code) = reg.try_exit(entry.pid) {
                resolved = entry.record_reaped_exit(code, reg, true);
            } else {
                entry.drain_pipe_nonblocking(TERMINAL_READ_BUDGET);
            }
        } else {
            entry.drain_pipe_nonblocking(MAX_TERMINAL_OUTPUT_BYTES);
            if !entry.pgid_alive() {
                entry.force_kill_at = None;
            }
        }
        let (output_str, json_truncated) =
            truncate_tail_for_json(entry.output.as_string(), MAX_TERMINAL_OUTPUT_BYTES);
        let mut body = json!({
            "output": output_str,
            "truncated": entry.output.is_truncated() || json_truncated,
        });
        if let Some(status) = &entry.exit_status {
            body["exitStatus"] = status.to_json();
        }
        TerminalDispatchResult {
            immediate: Some(HostCallResult::Ok(body)),
            resolved_waiters: resolved,
        }
    }

    fn handle_wait_for_exit(
        &mut self,
        id: HostCallId,
        params: &Value,
        reg: &Registry,
    ) -> TerminalDispatchResult {
        let tid = match require_terminal_id(params) {
            Ok(id) => id,
            Err(err) => {
                return TerminalDispatchResult {
                    immediate: Some(err),
                    resolved_waiters: Vec::new(),
                };
            }
        };
        let total_waiters: usize = self.terminals.values().map(|e| e.waiters.len()).sum();
        let Some(entry) = self.terminals.get_mut(tid) else {
            return TerminalDispatchResult {
                immediate: Some(unknown_terminal_err(tid)),
                resolved_waiters: Vec::new(),
            };
        };
        if let Some(status) = entry.exit_status.clone() {
            entry.drain_pipe_nonblocking(MAX_TERMINAL_OUTPUT_BYTES);
            if !entry.pgid_alive() {
                entry.force_kill_at = None;
            }
            return TerminalDispatchResult {
                immediate: Some(HostCallResult::Ok(status.to_json())),
                resolved_waiters: Vec::new(),
            };
        }
        if let Some(code) = reg.try_exit(entry.pid) {
            let resolved = entry.record_reaped_exit(code, reg, true);
            let status = entry
                .exit_status
                .clone()
                .unwrap_or_else(|| TerminalExitStatus::from_wait_code(code));
            return TerminalDispatchResult {
                immediate: Some(HostCallResult::Ok(status.to_json())),
                resolved_waiters: resolved,
            };
        }
        if total_waiters >= MAX_TERMINAL_WAITERS_PER_SESSION {
            return TerminalDispatchResult {
                immediate: Some(HostCallResult::Err {
                    code: -32603,
                    message: format!(
                        "too many pending terminal/wait_for_exit requests (limit {MAX_TERMINAL_WAITERS_PER_SESSION})"
                    ),
                }),
                resolved_waiters: Vec::new(),
            };
        }
        entry.waiters.push(id);
        TerminalDispatchResult::default()
    }

    fn handle_kill(&mut self, params: &Value, reg: &Registry) -> TerminalDispatchResult {
        let tid = match require_terminal_id(params) {
            Ok(id) => id,
            Err(err) => {
                return TerminalDispatchResult {
                    immediate: Some(err),
                    resolved_waiters: Vec::new(),
                };
            }
        };
        let Some(entry) = self.terminals.get_mut(tid) else {
            return TerminalDispatchResult {
                immediate: Some(unknown_terminal_err(tid)),
                resolved_waiters: Vec::new(),
            };
        };
        let mut resolved = Vec::new();
        if entry.exit_status.is_none() {
            if let Some(code) = reg.try_exit(entry.pid) {
                resolved = entry.record_reaped_exit(code, reg, true);
            }
        }
        if entry.signal_group_if_alive(Signal::SIGTERM) {
            if entry.force_kill_at.is_none() {
                entry.force_kill_at = Some(Instant::now() + TERMINAL_KILL_GRACE);
            }
        } else {
            entry.force_kill_at = None;
        }
        TerminalDispatchResult {
            immediate: Some(HostCallResult::Ok(json!({}))),
            resolved_waiters: resolved,
        }
    }

    fn handle_release(&mut self, params: &Value, reg: &Registry) -> TerminalDispatchResult {
        let tid = match require_terminal_id(params) {
            Ok(id) => id,
            Err(err) => {
                return TerminalDispatchResult {
                    immediate: Some(err),
                    resolved_waiters: Vec::new(),
                };
            }
        };
        let Some(mut entry) = self.terminals.remove(tid) else {
            return TerminalDispatchResult {
                immediate: Some(unknown_terminal_err(tid)),
                resolved_waiters: Vec::new(),
            };
        };
        self.key_to_id.remove(&entry.key);
        let mut resolved = Vec::new();
        if entry.exit_status.is_none() {
            if let Some(code) = reg.try_exit(entry.pid) {
                resolved.extend(entry.record_reaped_exit(code, reg, false));
            }
        } else {
            let _ = entry.pgid_alive();
        }
        let _ = entry.signal_group_if_alive(Signal::SIGKILL);
        entry.pgid_dead = true;
        entry.pipe = None;
        if entry.watching_exit {
            reg.unwatch_exit(entry.pid);
            entry.watching_exit = false;
        }
        let status = entry.exit_status.clone().unwrap_or(TerminalExitStatus {
            exit_code: None,
            signal: Some("SIGKILL".into()),
        });
        resolved.extend(entry.take_waiters_with(&status));
        TerminalDispatchResult {
            immediate: Some(HostCallResult::Ok(json!({}))),
            resolved_waiters: resolved,
        }
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.in_flight_creates.clear();
        for (_, mut entry) in self.terminals.drain() {
            if entry.exit_status.is_none() {
                if let Some(reg) = &self.reg_cleanup {
                    if let Some(code) = reg.try_exit(entry.pid) {
                        entry.exit_status = Some(TerminalExitStatus::from_wait_code(code));
                        let _ = entry.pgid_alive();
                    }
                }
            } else {
                let _ = entry.pgid_alive();
            }
            let _ = entry.signal_group_if_alive(Signal::SIGKILL);
            entry.pgid_dead = true;
            entry.pipe = None;
            if entry.watching_exit {
                if let Some(reg) = &self.reg_cleanup {
                    reg.unwatch_exit(entry.pid);
                }
                entry.watching_exit = false;
            }
        }
        self.key_to_id.clear();
    }
}

struct ValidatedCreate {
    command: String,
    args: Vec<String>,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    output_byte_limit: usize,
}

fn require_terminal_id(params: &Value) -> Result<&str, HostCallResult> {
    params
        .get("terminalId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HostCallResult::Err {
            code: -32602,
            message: "terminalId must be a non-empty string".into(),
        })
}

fn unknown_terminal_err(tid: &str) -> HostCallResult {
    HostCallResult::Err {
        code: -32002,
        message: format!("unknown terminal `{tid}`"),
    }
}

fn validate_create_params(
    params: &Value,
    fs_policy: &FsPathPolicy,
) -> Result<ValidatedCreate, (i64, String)> {
    let command = params
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "command must be a string".to_string()))?;
    if command.trim().is_empty() {
        return Err((-32602, "command must not be empty".into()));
    }
    if command.len() > MAX_TERMINAL_COMMAND_BYTES || command.contains('\0') {
        return Err((-32602, "command is invalid or exceeds length limit".into()));
    }

    let args = match params.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_TERMINAL_ARGS {
                return Err((-32602, format!("too many args (limit {MAX_TERMINAL_ARGS})")));
            }
            let mut total_bytes = 0usize;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| (-32602, "args entries must be strings".to_string()))?;
                if s.contains('\0') {
                    return Err((-32602, "args must not contain NUL bytes".into()));
                }
                total_bytes = total_bytes.saturating_add(s.len());
                if total_bytes > MAX_TERMINAL_ARGS_BYTES {
                    return Err((
                        -32602,
                        format!("args exceed maximum total size ({MAX_TERMINAL_ARGS_BYTES} bytes)"),
                    ));
                }
                out.push(s.to_string());
            }
            out
        }
        Some(_) => return Err((-32602, "args must be an array of strings".into())),
    };

    let cwd_raw = match params.get("cwd") {
        None | Some(Value::Null) => fs_policy.cwd.to_string_lossy().into_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err((-32602, "cwd must be a string".into())),
    };
    let resolved_cwd = fs_policy.resolve_and_check(&cwd_raw, false)?;
    if !resolved_cwd.is_dir() {
        return Err((-32602, format!("cwd `{cwd_raw}` is not a directory")));
    }

    if command.contains('/') {
        let cmd_path = Path::new(command);
        if cmd_path.is_absolute() {
            let resolved_cmd = resolve_for_denylist_check(cmd_path)?;
            if is_in_denylist(&resolved_cmd, &fs_policy.denylist) {
                return Err((
                    -32001,
                    format!("access denied: command `{command}` is inside a protected directory"),
                ));
            }
        } else {
            let joined = resolved_cwd.join(cmd_path);
            let joined_s = joined.to_string_lossy();
            fs_policy.resolve_and_check(&joined_s, false)?;
        }
    }

    let env = validate_caller_env(params.get("env"))?;

    let output_byte_limit = match params.get("outputByteLimit") {
        None | Some(Value::Null) => MAX_TERMINAL_OUTPUT_BYTES,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                (
                    -32602,
                    "outputByteLimit must be a non-negative integer".to_string(),
                )
            })?;
            usize::try_from(n)
                .unwrap_or(MAX_TERMINAL_OUTPUT_BYTES)
                .min(MAX_TERMINAL_OUTPUT_BYTES)
        }
    };

    Ok(ValidatedCreate {
        command: command.to_string(),
        args,
        cwd: resolved_cwd,
        env,
        output_byte_limit,
    })
}

fn validate_caller_env(env_val: Option<&Value>) -> Result<Vec<(String, String)>, (i64, String)> {
    let Some(val) = env_val else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr = val.as_array().ok_or_else(|| {
        (
            -32602,
            "env must be an array of {name, value} objects".to_string(),
        )
    })?;
    if arr.len() > MAX_TERMINAL_ENV_ENTRIES {
        return Err((
            -32602,
            format!("too many env entries (limit {MAX_TERMINAL_ENV_ENTRIES})"),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item
            .as_object()
            .ok_or_else(|| (-32602, "env entries must be objects".to_string()))?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32602, "env entry name must be a string".to_string()))?;
        let value = obj
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32602, "env entry value must be a string".to_string()))?;
        if !is_valid_env_name(name) || name.len() > MAX_TERMINAL_ENV_KEY_BYTES {
            return Err((-32602, format!("invalid env variable name `{name}`")));
        }
        if value.len() > MAX_TERMINAL_ENV_VAL_BYTES || value.contains('\0') {
            return Err((-32602, format!("invalid env variable value for `{name}`")));
        }
        if is_blocked_caller_env(name) {
            return Err((
                -32001,
                format!("env variable `{name}` is not permitted for terminal callbacks"),
            ));
        }
        out.push((name.to_string(), value.to_string()));
    }
    Ok(out)
}

fn is_valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_blocked_caller_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if BLOCKED_CALLER_ENV_PREFIXES
        .iter()
        .any(|p| upper.starts_with(p))
    {
        return true;
    }
    if BLOCKED_CALLER_ENV_EXACT.iter().any(|e| upper == *e) {
        return true;
    }
    BLOCKED_CALLER_ENV_SUBSTRINGS
        .iter()
        .any(|sub| upper.contains(sub))
}

fn strip_terminal_host_secrets(env: &mut Vec<(String, String)>) {
    env.retain(|(k, _)| {
        let upper = k.to_ascii_uppercase();
        if upper.starts_with("PROTOAGENT_") {
            return false;
        }
        if STRIPPED_HOST_ENV_EXACT.iter().any(|e| upper == *e) {
            return false;
        }
        !STRIPPED_HOST_ENV_SUBSTRINGS
            .iter()
            .any(|sub| upper.contains(sub))
    });
}

fn resolve_for_denylist_check(path: &Path) -> Result<PathBuf, (i64, String)> {
    if path.exists() {
        return fs::canonicalize(path)
            .map_err(|e| (-32002, format!("cannot resolve `{}`: {e}", path.display())));
    }
    let mut existing = path;
    let mut tail = Vec::new();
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
                "path traversal (`..`) in command path is denied".into(),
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
            _ => return Err((-32001, "invalid path component in command path".into())),
        }
    }
    Ok(base)
}

fn is_in_denylist(resolved: &Path, denylist: &[PathBuf]) -> bool {
    denylist.iter().any(|denied| {
        resolve_for_denylist_check(denied).is_ok_and(|canon| resolved.starts_with(&canon))
    })
}

fn build_terminal_sandbox_policy(fs_policy: &FsPathPolicy, base: &SandboxPolicy) -> SandboxPolicy {
    let mut policy = base.clone();
    policy.read_only_workdir |= fs_policy.read_only_workdir;
    policy.ctl_sock = None;
    policy.extra_env_allowlist.clear();

    for dir in &fs_policy.additional_directories {
        if let Ok(canon) = fs::canonicalize(dir) {
            if !canon.is_dir() || is_in_denylist(&canon, &fs_policy.denylist) {
                continue;
            }
            if policy.read_only_workdir {
                // `ro_mounts` emits `--ro-bind` on Linux and `(deny file-write*)` on macOS
                // Seatbelt (whereas `readonly_paths` omits the write denial on macOS).
                if !policy.ro_mounts.contains(&canon) {
                    policy.ro_mounts.push(canon);
                }
            } else if !policy.writable_paths.contains(&canon) {
                policy.writable_paths.push(canon);
            }
        }
    }
    // `SandboxPolicy::deny_paths` fails explicitly on missing directories; add only existing ones.
    for denied in &fs_policy.denylist {
        if denied.is_dir() && !policy.deny_paths.contains(denied) {
            policy.deny_paths.push(denied.clone());
        }
    }
    policy
}

fn build_terminal_sandboxed_command(
    fs_policy: &FsPathPolicy,
    sandbox_policy: Option<&SandboxPolicy>,
    resolved_cwd: &Path,
    command: &str,
    args: &[String],
    caller_env: &[(String, String)],
) -> Result<SandboxedCommand, (i64, String)> {
    if let Some(base) = sandbox_policy {
        let policy = build_terminal_sandbox_policy(fs_policy, base);
        let mut boxed = wrap_exec_command_in(&policy, resolved_cwd, command, args, caller_env)
            .map_err(|e| (-32001, format!("sandbox rejected terminal command: {e}")))?;
        strip_terminal_host_secrets(&mut boxed.env);
        for (k, v) in caller_env {
            boxed.env.retain(|(ek, _)| ek != k);
            boxed.env.push((k.clone(), v.clone()));
        }
        return Ok(boxed);
    }

    if fs_policy.read_only_workdir {
        return Err((
            -32001,
            "terminal execution denied: read_only_workdir requires OS sandbox".into(),
        ));
    }

    let host_env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let mut env = protoagent_sys::sandbox::sanitize_env(&host_env, &[]);
    strip_terminal_host_secrets(&mut env);
    for (k, v) in caller_env {
        env.retain(|(ek, _)| ek != k);
        env.push((k.clone(), v.clone()));
    }
    Ok(SandboxedCommand {
        program: command.to_string(),
        args: args.to_vec(),
        env,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::Manager;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("pa-hostcb-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn policy_for(cwd: &Path, read_only: bool) -> FsPathPolicy {
        FsPathPolicy {
            cwd: cwd.to_path_buf(),
            additional_directories: Vec::new(),
            read_only_workdir: read_only,
            denylist: vec![cwd.join(".ssh")],
        }
    }

    /// Inside a sandboxed pipeline step (the CI gate) bwrap cannot make a second namespace.
    fn skipped_in_a_sandboxed_step(test: &str) -> bool {
        let nested = std::env::var_os("PROTOAGENT_CTL").is_some()
            && protoagent_sys::output(Command::new("bwrap").args(["--ro-bind", "/", "/", "true"]))
                .is_ok_and(|o| !o.status.success());
        if nested {
            eprintln!("{test}: skipped, no nested bwrap in a sandboxed step");
        }
        nested
    }

    fn make_workers(pa_home: &Path) -> Arc<FsWorkers> {
        let blobs = Arc::new(crate::blobs::BlobStore::new(pa_home.join("logs")));
        Arc::new(FsWorkers::spawn(blobs, Arc::new(HashSet::new)).unwrap())
    }

    fn call_sync(
        tm: &mut TerminalManager,
        id: HostCallId,
        method: &str,
        params: &Value,
        reg: &Registry,
        mb: &Arc<DriverMailbox>,
        workers: &FsWorkers,
    ) -> TerminalDispatchResult {
        let res = tm.handle_call(id, method, params, reg, mb, Some(workers));
        if method == "terminal/create" && res.immediate.is_none() {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let mut drained = mb.drain_terminal_creates();
                if let Some(o) = drained.pop() {
                    assert!(drained.is_empty(), "unexpected extra terminal create");
                    assert_eq!(o.id, id);
                    let imm = tm.complete_create(o, reg).map(|(_, r)| r);
                    return TerminalDispatchResult {
                        immediate: imm,
                        resolved_waiters: Vec::new(),
                    };
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for async terminal/create completion"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        res
    }

    fn wait_pid_gone(pid: i32, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if protoagent_sys::proc_info(pid).is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "process {pid} still present (or zombie): {:?}",
            protoagent_sys::proc_info(pid)
        );
    }

    fn pump_until_exit(
        tm: &mut TerminalManager,
        reg: &Registry,
        timeout: Duration,
    ) -> Vec<(HostCallId, HostCallResult)> {
        let deadline = Instant::now() + timeout;
        let mut resolved = Vec::new();
        while Instant::now() < deadline {
            let keys: Vec<u64> = tm.poll_fds().map(|(k, _)| k).collect();
            for k in keys {
                tm.on_pipe_ready(k);
            }
            resolved.extend(tm.poll_exits(reg, Instant::now()));
            if !resolved.is_empty() {
                return resolved;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for terminal exit");
    }

    #[test]
    fn terminal_output_ring_truncates_at_4_mib_and_preserves_utf8_boundaries() {
        let mut ring = TerminalOutputRing::new(MAX_TERMINAL_OUTPUT_BYTES);
        let head = vec![b'A'; MAX_TERMINAL_OUTPUT_BYTES];
        ring.push(&head);
        assert!(!ring.is_truncated());
        assert_eq!(ring.len(), MAX_TERMINAL_OUTPUT_BYTES);

        ring.push(b"TAIL");
        assert!(ring.is_truncated());
        assert_eq!(ring.len(), MAX_TERMINAL_OUTPUT_BYTES);
        let s = ring.as_string();
        assert!(s.ends_with("TAIL"));
        assert!(s.starts_with('A'));

        // Multi-byte UTF-8 boundary: truncating in the middle of "é" drops continuation bytes.
        let mut small = TerminalOutputRing::new(5);
        small.push("aébc".as_bytes()); // bytes: [b'a', 0xC3, 0xA9, b'b', b'c'] (len 5)
        assert!(!small.is_truncated());
        small.push(b"d"); // drops leading 'a' -> [0xC3, 0xA9, b'b', b'c', b'd']
        assert!(small.is_truncated());
        assert_eq!(small.as_string(), "ébcd");

        let mut mid = TerminalOutputRing::new(4);
        mid.push("éabcd".as_bytes()); // len 6, last 4 bytes are "abcd"
        assert!(mid.is_truncated());
        assert_eq!(mid.as_string(), "abcd");

        let mut mid2 = TerminalOutputRing::new(4);
        mid2.push("aébc".as_bytes()); // len 5, last 4 bytes start at 0xC3 -> "ébc"
        assert!(mid2.is_truncated());
        assert_eq!(mid2.as_string(), "ébc");

        let mut mid3 = TerminalOutputRing::new(4);
        mid3.push("éé".as_bytes()); // len 4, exact fit
        assert!(!mid3.is_truncated());
        assert_eq!(mid3.as_string(), "éé");

        let mut mid4 = TerminalOutputRing::new(3);
        mid4.push("éé".as_bytes()); // len 4, last 3 bytes start at 0xA9 (continuation) -> "é"
        assert!(mid4.is_truncated());
        assert_eq!(mid4.as_string(), "é");

        // Split multi-byte UTF-8 across chunks when eviction trims the leading byte.
        let mut split1 = TerminalOutputRing::new(3);
        split1.push(&[b'a', 0xC3]);
        split1.push(&[0xA9, b'x', b'y']);
        assert!(split1.is_truncated());
        assert_eq!(split1.as_string(), "xy");

        let mut split2 = TerminalOutputRing::new(4);
        split2.push(&[b'a', b'b', 0xE2, 0x82]);
        split2.push(&[0xAC, b'x', b'y']);
        assert!(split2.is_truncated());
        assert_eq!(split2.as_string(), "xy");
    }

    #[test]
    fn terminal_cwd_containment_blocks_traversal_symlink_escape_and_denylist() {
        let root = temp_dir("cwd");
        let cwd = root.join("work");
        let outside = root.join("outside");
        let denied = cwd.join(".ssh");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&denied).unwrap();
        let link = cwd.join("escape");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        fs::write(cwd.join("file.txt"), "x").unwrap();

        let policy = policy_for(&cwd, false);

        assert!(validate_create_params(&json!({ "command": "true" }), &policy).is_ok());
        assert!(validate_create_params(
            &json!({ "command": "true", "cwd": "../outside" }),
            &policy
        )
        .is_err());
        assert!(
            validate_create_params(&json!({ "command": "true", "cwd": "escape" }), &policy)
                .is_err()
        );
        assert!(
            validate_create_params(&json!({ "command": "true", "cwd": ".ssh" }), &policy).is_err()
        );
        assert!(
            validate_create_params(&json!({ "command": "true", "cwd": "file.txt" }), &policy)
                .is_err()
        );
        assert!(validate_create_params(&json!({ "command": "../outside/evil" }), &policy).is_err());
        assert!(validate_create_params(
            &json!({ "command": cwd.join(".ssh/run").to_string_lossy() }),
            &policy
        )
        .is_err());
        assert!(validate_create_params(
            &json!({ "command": "true", "outputByteLimit": -1 }),
            &policy
        )
        .is_err());
        assert!(validate_create_params(
            &json!({ "command": "true", "outputByteLimit": "100" }),
            &policy
        )
        .is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_env_and_command_validation_blocks_sockets_and_secrets() {
        for bad in [
            "PROTOAGENT_CTL",
            "PROTOAGENT_HOME",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "PATH",
            "HOME",
            "SHELL",
            "BASH_ENV",
            "SSH_AUTH_SOCK",
            "XDG_RUNTIME_DIR",
            "MY_SECRET",
            "GITHUB_TOKEN",
            "OPENAI_API_KEY",
            "DB_PASSWORD",
            "AUTH_HEADER",
        ] {
            let err = validate_caller_env(Some(&json!([{ "name": bad, "value": "x" }])))
                .expect_err(&format!("{bad} must be rejected"));
            assert_eq!(err.0, -32001, "{bad}");
        }
        assert!(validate_caller_env(Some(&json!([{ "name": "BAD-NAME", "value": "x" }]))).is_err());
        assert!(validate_caller_env(Some(
            &json!([{ "name": "NO_COLOR", "value": "1" }, { "name": "TERM", "value": "dumb" }])
        ))
        .is_ok());

        let mut env = vec![
            ("PATH".into(), "/usr/bin".into()),
            ("ANTHROPIC_API_KEY".into(), "sk-ant".into()),
            ("OPENAI_API_KEY".into(), "sk-oai".into()),
            ("GEMINI_API_KEY".into(), "gm".into()),
            ("CLAUDE_CONFIG_DIR".into(), "/cfg".into()),
            ("XDG_RUNTIME_DIR".into(), "/run/user/1000".into()),
            ("PROTOAGENT_CTL".into(), "/tmp/ctl.sock".into()),
            ("CUSTOM_TOKEN".into(), "tok".into()),
            ("NO_COLOR".into(), "1".into()),
        ];
        strip_terminal_host_secrets(&mut env);
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["PATH", "NO_COLOR"]);
    }

    #[test]
    fn terminal_read_only_workdir_enforces_sandbox_and_fails_closed_without_sandbox() {
        let root = temp_dir("ro");
        let cwd = root.join("work");
        let extra = root.join("extra");
        let run_dir = root.join("run");
        let pa_home = root.join("pa-home");
        let user_home = root.join("user");
        let denied = cwd.join(".ssh");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&extra).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        fs::create_dir_all(&user_home).unwrap();
        fs::create_dir_all(&denied).unwrap();
        fs::write(cwd.join("tracked.txt"), "ok").unwrap();
        let ctl = pa_home.join("ctl.sock");
        fs::write(&ctl, "").unwrap();

        let mut fs_pol = policy_for(&cwd, true);
        fs_pol.additional_directories.push(extra.clone());
        // Without OS sandbox, read_only_workdir must fail closed.
        let err = build_terminal_sandboxed_command(&fs_pol, None, &cwd, "echo", &[], &[])
            .expect_err("read_only_workdir without sandbox must fail closed");
        assert_eq!(err.0, -32001);

        // With sandbox policy (using stand-in bwrap binary), verify Linux + macOS SBPL flags.
        let sb_pol = SandboxPolicy {
            workdir: cwd.clone(),
            run_dir: Some(run_dir.clone()),
            ctl_sock: Some(ctl),
            protoagent_home: pa_home,
            user_home,
            writable_paths: Vec::new(),
            readonly_paths: Vec::new(),
            extra_env_allowlist: vec!["LEAKY_CUSTOM_KEY".into()],
            read_only_workdir: false,
            ro_mounts: Vec::new(),
            deny_paths: Vec::new(),
            bwrap_bin: Some(PathBuf::from("/bin/sh")),
        };
        let wd_canon = fs::canonicalize(&cwd)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let extra_canon = fs::canonicalize(&extra)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let denied_canon = fs::canonicalize(&denied)
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let effective = build_terminal_sandbox_policy(&fs_pol, &sb_pol);
        let sbpl = protoagent_sys::sandbox::macos_seatbelt_profile(&effective);
        assert!(
            sbpl.contains(&format!("(deny file-write* (subpath \"{wd_canon}\"))")),
            "macOS SBPL must deny writes to read_only_workdir: {sbpl}"
        );
        assert!(
            sbpl.contains(&format!("(deny file-write* (subpath \"{extra_canon}\"))")),
            "macOS SBPL must deny writes to additional_directories under read_only_workdir: {sbpl}"
        );
        assert!(
            sbpl.contains(&format!(
                "(deny file-read* file-write* (subpath \"{denied_canon}\"))"
            )),
            "macOS SBPL must deny denylist paths: {sbpl}"
        );
        assert!(
            !sbpl.contains("ctl.sock"),
            "ctl_sock must not appear in terminal SBPL profile: {sbpl}"
        );

        let args = vec!["hi".to_string()];
        let caller_env = vec![("NO_COLOR".to_string(), "1".to_string())];
        let boxed = build_terminal_sandboxed_command(
            &fs_pol,
            Some(&sb_pol),
            &cwd,
            "echo",
            &args,
            &caller_env,
        )
        .expect("sandboxed command");
        if boxed.program == "/usr/bin/sandbox-exec" {
            assert_eq!(boxed.args.first().map(String::as_str), Some("-p"));
            assert_eq!(
                boxed.args.get(2..).unwrap_or(&[]),
                ["--", "echo", "hi"],
                "unexpected sandbox-exec command tail: {:?}",
                boxed.args
            );
            let profile = &boxed.args[1];
            assert!(
                profile.contains(&format!("(deny file-write* (subpath \"{wd_canon}\"))")),
                "sandbox-exec profile must deny writes to read_only_workdir: {profile}"
            );
            assert!(
                profile.contains(&format!("(deny file-write* (subpath \"{extra_canon}\"))")),
                "sandbox-exec profile must deny writes to additional_directories: {profile}"
            );
            assert!(
                profile.contains(&format!(
                    "(deny file-read* file-write* (subpath \"{denied_canon}\"))"
                )),
                "sandbox-exec profile must deny denylist paths: {profile}"
            );
            assert!(
                !profile.contains("ctl.sock"),
                "ctl_sock must not be allowed in terminal sandbox-exec profile: {profile}"
            );
        } else {
            assert!(boxed
                .args
                .windows(3)
                .any(|w| w == ["--ro-bind", &wd_canon, &wd_canon]));
            assert!(boxed
                .args
                .windows(3)
                .any(|w| w == ["--ro-bind", &extra_canon, &extra_canon]));
            assert!(boxed
                .args
                .windows(2)
                .any(|w| w == ["--tmpfs", &denied_canon]));
            assert!(
                !boxed.args.iter().any(|a| a.contains("ctl.sock")),
                "ctl_sock must not be bound into terminal command: {:?}",
                boxed.args
            );
        }
        assert!(boxed.env.iter().any(|(k, v)| k == "NO_COLOR" && v == "1"));
        assert!(!boxed.env.iter().any(|(k, _)| {
            matches!(
                k.as_str(),
                "ANTHROPIC_API_KEY"
                    | "OPENAI_API_KEY"
                    | "GEMINI_API_KEY"
                    | "CLAUDE_CONFIG_DIR"
                    | "XDG_RUNTIME_DIR"
                    | "PROTOAGENT_CTL"
                    | "LEAKY_CUSTOM_KEY"
            )
        }));

        // Optional live sandbox check (skipped inside sandboxed pipeline steps).
        if !skipped_in_a_sandboxed_step("terminal_read_only_workdir_live_bwrap") {
            let live_sb = SandboxPolicy {
                bwrap_bin: None,
                ..sb_pol
            };
            let script = format!(
                "set -e; test -f tracked.txt; echo inside > '{}/entered.ok'; ! (echo bad > blocked.txt 2>/dev/null); ! (echo bad > '{}/blocked_extra.txt' 2>/dev/null)",
                run_dir.display(),
                extra.display()
            );
            let live_boxed = build_terminal_sandboxed_command(
                &fs_pol,
                Some(&live_sb),
                &cwd,
                "sh",
                &["-c".into(), script],
                &[],
            )
            .expect("live sandbox");
            let out = protoagent_sys::output(
                Command::new(&live_boxed.program)
                    .args(&live_boxed.args)
                    .current_dir(&cwd)
                    .env_clear()
                    .envs(live_boxed.env),
            )
            .expect("run sandbox");
            assert!(
                out.status.success(),
                "sandbox failed to enter or allowed ro write: status={:?}, stderr={}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(run_dir.join("entered.ok").exists());
            assert!(!cwd.join("blocked.txt").exists());
            assert!(!extra.join("blocked_extra.txt").exists());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_eight_concurrent_cap_enforced_and_freed_by_release() {
        let root = temp_dir("cap");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let workers = make_workers(&pa_home);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        let mut ids = Vec::new();
        for i in 0..MAX_TERMINALS_PER_SESSION {
            let res = call_sync(
                &mut tm,
                HostCallId(i as u64 + 1),
                "terminal/create",
                &json!({ "command": "sleep", "args": ["30"] }),
                &mgr.reg,
                &mb,
                &workers,
            );
            match res.immediate.unwrap() {
                HostCallResult::Ok(v) => ids.push(v["terminalId"].as_str().unwrap().to_string()),
                other => panic!("expected Ok for slot {i}, got {other:?}"),
            }
        }
        let extra = call_sync(
            &mut tm,
            HostCallId(99),
            "terminal/create",
            &json!({ "command": "true" }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(matches!(
            extra.immediate,
            Some(HostCallResult::Err { code: -32001, .. })
        ));

        let rel = call_sync(
            &mut tm,
            HostCallId(100),
            "terminal/release",
            &json!({ "terminalId": ids[0] }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(matches!(rel.immediate, Some(HostCallResult::Ok(_))));
        let replacement = call_sync(
            &mut tm,
            HostCallId(101),
            "terminal/create",
            &json!({ "command": "true" }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(matches!(replacement.immediate, Some(HostCallResult::Ok(_))));

        tm.shutdown_all(&mgr.reg);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_round_trip_wait_before_and_after_exit() {
        let root = temp_dir("roundtrip");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let workers = make_workers(&pa_home);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        // Case 1: wait_for_exit registered BEFORE exit.
        let tid1 = match call_sync(
            &mut tm,
            HostCallId(1),
            "terminal/create",
            &json!({ "command": "sh", "args": ["-c", "sleep 0.1; echo hello-before; exit 7"] }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .unwrap()
        {
            HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        };
        let wait_res = call_sync(
            &mut tm,
            HostCallId(2),
            "terminal/wait_for_exit",
            &json!({ "terminalId": tid1 }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(wait_res.immediate.is_none(), "must pend while running");
        let resolved = pump_until_exit(&mut tm, &mgr.reg, Duration::from_secs(5));
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].0, HostCallId(2));
        match &resolved[0].1 {
            HostCallResult::Ok(v) => {
                assert_eq!(v["exitCode"], 7);
                assert!(v["signal"].is_null());
            }
            other => panic!("{other:?}"),
        }
        let out1 = call_sync(
            &mut tm,
            HostCallId(3),
            "terminal/output",
            &json!({ "terminalId": tid1 }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .unwrap();
        match out1 {
            HostCallResult::Ok(v) => {
                assert!(v["output"].as_str().unwrap().contains("hello-before"));
                assert_eq!(v["truncated"], false);
                assert_eq!(v["exitStatus"]["exitCode"], 7);
            }
            other => panic!("{other:?}"),
        }
        call_sync(
            &mut tm,
            HostCallId(4),
            "terminal/release",
            &json!({ "terminalId": tid1 }),
            &mgr.reg,
            &mb,
            &workers,
        );

        // Case 2: wait_for_exit called AFTER exit resolves immediately.
        let tid2 = match call_sync(
            &mut tm,
            HostCallId(5),
            "terminal/create",
            &json!({ "command": "sh", "args": ["-c", "echo done-fast"] }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .unwrap()
        {
            HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        };
        let pid2 = tm.terminal_pid(&tid2).unwrap();
        assert!(mgr.reg.wait_exit(pid2, Duration::from_secs(5)).is_some());
        let wait_after = call_sync(
            &mut tm,
            HostCallId(6),
            "terminal/wait_for_exit",
            &json!({ "terminalId": tid2 }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .expect("must resolve immediately after exit");
        match wait_after {
            HostCallResult::Ok(v) => {
                assert_eq!(v["exitCode"], 0);
                assert!(v["signal"].is_null());
            }
            other => panic!("{other:?}"),
        }
        call_sync(
            &mut tm,
            HostCallId(7),
            "terminal/release",
            &json!({ "terminalId": tid2 }),
            &mgr.reg,
            &mb,
            &workers,
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_kill_terminates_process_group_and_escalates_on_sigterm_trap() {
        let root = temp_dir("kill");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let pid_file = cwd.join("grandchild.pid");
        let mgr = Manager::new(pa_home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let workers = make_workers(&pa_home);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        let script = format!(
            "trap '' TERM; (trap '' TERM; sleep 60) & echo $! > '{}'; wait",
            pid_file.display()
        );
        let tid = match call_sync(
            &mut tm,
            HostCallId(1),
            "terminal/create",
            &json!({ "command": "sh", "args": ["-c", script] }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .unwrap()
        {
            HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() {
            assert!(Instant::now() < deadline, "grandchild pid file not written");
            std::thread::sleep(Duration::from_millis(10));
        }
        let gpid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let lpid = tm.terminal_pid(&tid).unwrap();

        let wait_res = call_sync(
            &mut tm,
            HostCallId(2),
            "terminal/wait_for_exit",
            &json!({ "terminalId": tid }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(wait_res.immediate.is_none());

        let kill_res = call_sync(
            &mut tm,
            HostCallId(3),
            "terminal/kill",
            &json!({ "terminalId": tid }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(matches!(kill_res.immediate, Some(HostCallResult::Ok(_))));
        assert!(tm.has_pending_timers());

        let resolved = pump_until_exit(&mut tm, &mgr.reg, Duration::from_secs(5));
        assert_eq!(resolved[0].0, HostCallId(2));
        match &resolved[0].1 {
            HostCallResult::Ok(v) => {
                assert!(v["exitCode"].is_null());
                assert_eq!(v["signal"], "SIGKILL");
            }
            other => panic!("{other:?}"),
        }

        wait_pid_gone(lpid, Duration::from_secs(2));
        wait_pid_gone(gpid, Duration::from_secs(2));

        call_sync(
            &mut tm,
            HostCallId(4),
            "terminal/release",
            &json!({ "terminalId": tid }),
            &mgr.reg,
            &mb,
            &workers,
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_kill_release_and_shutdown_terminate_devnull_descendants() {
        let root = temp_dir("devnull-desc");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let workers = make_workers(&pa_home);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        let spawn_detached_leader = |tm: &mut TerminalManager,
                                     id: u64,
                                     pid_file: &Path,
                                     trap_term: bool|
         -> (String, i32, i32) {
            let trap = if trap_term { "trap '' TERM; " } else { "" };
            let script = format!(
                "({trap}exec sleep 60) </dev/null >/dev/null 2>&1 & echo $! > '{}'; exit 0",
                pid_file.display()
            );
            let tid = match call_sync(
                tm,
                HostCallId(id),
                "terminal/create",
                &json!({ "command": "sh", "args": ["-c", script] }),
                &mgr.reg,
                &mb,
                &workers,
            )
            .immediate
            .unwrap()
            {
                HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
                other => panic!("{other:?}"),
            };
            let lpid = tm.terminal_pid(&tid).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !pid_file.exists() {
                assert!(Instant::now() < deadline, "pid file not written");
                std::thread::sleep(Duration::from_millis(10));
            }
            let gpid: i32 = fs::read_to_string(pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert!(mgr.reg.wait_exit(lpid, Duration::from_secs(5)).is_some());
            // Drain the leader's pipe until EOF so `entry.pipe` is `None`.
            let deadline = Instant::now() + Duration::from_secs(5);
            while tm.terminals.get(&tid).unwrap().pipe.is_some() {
                let keys: Vec<u64> = tm.poll_fds().map(|(k, _)| k).collect();
                for k in keys {
                    tm.on_pipe_ready(k);
                }
                assert!(Instant::now() < deadline, "leader pipe did not reach EOF");
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = tm.poll_exits(&mgr.reg, Instant::now());
            assert!(tm.terminals.get(&tid).unwrap().exit_status.is_some());
            assert!(tm.terminals.get(&tid).unwrap().pipe.is_none());
            assert!(
                protoagent_sys::proc_info(gpid).is_some_and(|p| !p.zombie),
                "descendant must still be alive after leader exit + pipe close"
            );
            (tid, lpid, gpid)
        };

        // Case 1: terminal/kill with SIGTERM-trapping descendant after leader exit & pipe close.
        let (tid_kill, l_kill, g_kill) =
            spawn_detached_leader(&mut tm, 1, &cwd.join("kill.pid"), true);
        let res = call_sync(
            &mut tm,
            HostCallId(2),
            "terminal/kill",
            &json!({ "terminalId": tid_kill }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(matches!(res.immediate, Some(HostCallResult::Ok(_))));
        assert!(
            tm.has_pending_timers(),
            "SIGKILL escalation timer must remain armed for live /dev/null descendant"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while tm.has_pending_timers() {
            let _ = tm.poll_exits(&mgr.reg, Instant::now());
            assert!(Instant::now() < deadline, "kill timer did not escalate");
            std::thread::sleep(Duration::from_millis(15));
        }
        wait_pid_gone(l_kill, Duration::from_secs(2));
        wait_pid_gone(g_kill, Duration::from_secs(2));
        call_sync(
            &mut tm,
            HostCallId(3),
            "terminal/release",
            &json!({ "terminalId": tid_kill }),
            &mgr.reg,
            &mb,
            &workers,
        );

        // Case 2: terminal/release after leader exit & pipe close.
        let (tid_rel, l_rel, g_rel) =
            spawn_detached_leader(&mut tm, 4, &cwd.join("rel.pid"), false);
        call_sync(
            &mut tm,
            HostCallId(5),
            "terminal/release",
            &json!({ "terminalId": tid_rel }),
            &mgr.reg,
            &mb,
            &workers,
        );
        wait_pid_gone(l_rel, Duration::from_secs(2));
        wait_pid_gone(g_rel, Duration::from_secs(2));

        // Case 3: shutdown_all after leader exit & pipe close.
        let (_tid_shut, l_shut, g_shut) =
            spawn_detached_leader(&mut tm, 6, &cwd.join("shut.pid"), false);
        tm.shutdown_all(&mgr.reg);
        wait_pid_gone(l_shut, Duration::from_secs(2));
        wait_pid_gone(g_shut, Duration::from_secs(2));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_already_exited_and_reaped_never_signals_stale_pgid_or_arms_timer() {
        let root = temp_dir("stale-pgid");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let workers = make_workers(&pa_home);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        // Case 1: handle_kill on reaped terminal before pipe is drained.
        let tid1 = match call_sync(
            &mut tm,
            HostCallId(1),
            "terminal/create",
            &json!({ "command": "true" }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .unwrap()
        {
            HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        };
        let pid1 = tm.terminal_pid(&tid1).unwrap();
        assert!(mgr.reg.wait_exit(pid1, Duration::from_secs(5)).is_some());
        wait_pid_gone(pid1, Duration::from_secs(2));
        assert!(
            tm.terminals.get(&tid1).unwrap().pipe.is_some(),
            "pipe has not been drained yet"
        );
        let k1 = call_sync(
            &mut tm,
            HostCallId(2),
            "terminal/kill",
            &json!({ "terminalId": tid1 }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(matches!(k1.immediate, Some(HostCallResult::Ok(_))));
        assert!(
            !tm.has_pending_timers(),
            "must not arm SIGKILL timer for already-reaped PGID"
        );
        assert!(tm.terminals.get(&tid1).unwrap().pgid_dead);

        // Case 2: complete_create with immediate exit on dead PGID latches pgid_dead.
        let (rx, _tx) = io::pipe().unwrap();
        let outcome = TerminalCreateOutcome {
            id: HostCallId(3),
            result: Ok(SpawnedTerminal {
                key: 999,
                pid: 999_999,
                pgid: 999_999,
                pipe: Some(fs::File::from(std::os::fd::OwnedFd::from(rx))),
                output_byte_limit: 4096,
                exit_status: Some(TerminalExitStatus::from_wait_code(0)),
                watching_exit: false,
                pgid_dead: false,
                reg: mgr.reg.clone(),
                armed: true,
            }),
        };
        let res = tm.complete_create(outcome, &mgr.reg).unwrap();
        let tid2 = match res.1 {
            HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        };
        assert!(tm.terminals.get(&tid2).unwrap().pgid_dead);
        let _ = call_sync(
            &mut tm,
            HostCallId(4),
            "terminal/kill",
            &json!({ "terminalId": tid2 }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(!tm.has_pending_timers());

        tm.shutdown_all(&mgr.reg);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_async_create_on_fs_callbacks_enforces_in_flight_cap_and_shutdown_cleanup() {
        let root = temp_dir("async-cap");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        let pids_dir = cwd.join("pids");
        fs::create_dir_all(&pids_dir).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let workers = make_workers(&pa_home);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        // Without fs_workers, terminal/create must fail cleanly without running fs syscalls inline.
        let no_pool = tm.handle_call(
            HostCallId(1),
            "terminal/create",
            &json!({ "command": "true" }),
            &mgr.reg,
            &mb,
            None,
        );
        assert!(matches!(
            no_pool.immediate,
            Some(HostCallResult::Err { code: -32603, .. })
        ));

        // Submit 8 creates without completing them yet: all count toward the 8-terminal cap.
        for i in 0..MAX_TERMINALS_PER_SESSION {
            let pid_file = pids_dir.join(format!("p{i}.pid"));
            let script = format!("echo $$ > '{}'; exec sleep 60", pid_file.display());
            let r = tm.handle_call(
                HostCallId(10 + i as u64),
                "terminal/create",
                &json!({ "command": "sh", "args": ["-c", script] }),
                &mgr.reg,
                &mb,
                Some(&workers),
            );
            assert!(r.immediate.is_none(), "create {i} must execute off-shard");
        }
        assert_eq!(tm.in_flight_creates_len(), MAX_TERMINALS_PER_SESSION);

        // 9th create is rejected immediately with -32001 even before the 8 finish spawning.
        let over = tm.handle_call(
            HostCallId(99),
            "terminal/create",
            &json!({ "command": "true" }),
            &mgr.reg,
            &mb,
            Some(&workers),
        );
        assert!(matches!(
            over.immediate,
            Some(HostCallResult::Err { code: -32001, .. })
        ));

        // Shutdown cancels in-flight creates and drops any already-queued SpawnedTerminals.
        tm.shutdown_all(&mgr.reg);
        drop(workers); // joins all fs-callbacks workers
        let queued = mb.close_and_drain_terminal_creates();
        for outcome in queued {
            assert!(tm.complete_create(outcome, &mgr.reg).is_none());
        }
        assert_eq!(tm.active_len(), 0);
        assert_eq!(tm.in_flight_creates_len(), 0);

        // Every process that managed to write its pid before cancellation must be gone.
        if let Ok(entries) = fs::read_dir(&pids_dir) {
            for ent in entries.flatten() {
                if let Ok(text) = fs::read_to_string(ent.path()) {
                    if let Ok(pid) = text.trim().parse::<i32>() {
                        wait_pid_gone(pid, Duration::from_secs(2));
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_release_and_shutdown_resolve_waiters_with_zero_zombies() {
        let root = temp_dir("shutdown");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home.clone(), std::process::id() as i32);
        mgr.start_background_tasks();
        let workers = make_workers(&pa_home);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        let tid1 = match call_sync(
            &mut tm,
            HostCallId(1),
            "terminal/create",
            &json!({ "command": "sleep", "args": ["60"] }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .unwrap()
        {
            HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        };
        let pid1 = tm.terminal_pid(&tid1).unwrap();
        call_sync(
            &mut tm,
            HostCallId(2),
            "terminal/wait_for_exit",
            &json!({ "terminalId": tid1 }),
            &mgr.reg,
            &mb,
            &workers,
        );
        let rel = call_sync(
            &mut tm,
            HostCallId(3),
            "terminal/release",
            &json!({ "terminalId": tid1 }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert_eq!(rel.resolved_waiters.len(), 1);
        assert_eq!(rel.resolved_waiters[0].0, HostCallId(2));

        let tid2 = match call_sync(
            &mut tm,
            HostCallId(4),
            "terminal/create",
            &json!({ "command": "sleep", "args": ["60"] }),
            &mgr.reg,
            &mb,
            &workers,
        )
        .immediate
        .unwrap()
        {
            HostCallResult::Ok(v) => v["terminalId"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        };
        let pid2 = tm.terminal_pid(&tid2).unwrap();
        call_sync(
            &mut tm,
            HostCallId(5),
            "terminal/wait_for_exit",
            &json!({ "terminalId": tid2 }),
            &mgr.reg,
            &mb,
            &workers,
        );
        let shut = tm.shutdown_all(&mgr.reg);
        assert_eq!(shut.len(), 1);
        assert_eq!(shut[0].0, HostCallId(5));
        assert_eq!(tm.active_len(), 0);

        assert!(mgr.reg.wait_exit(pid1, Duration::from_secs(2)).is_some());
        assert!(mgr.reg.wait_exit(pid2, Duration::from_secs(2)).is_some());
        wait_pid_gone(pid1, Duration::from_secs(2));
        wait_pid_gone(pid2, Duration::from_secs(2));

        // After shutdown, new creates are rejected cleanly.
        let post = call_sync(
            &mut tm,
            HostCallId(6),
            "terminal/create",
            &json!({ "command": "true" }),
            &mgr.reg,
            &mb,
            &workers,
        );
        assert!(matches!(
            post.immediate,
            Some(HostCallResult::Err { code: -32001, .. })
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_output_drains_full_buffer_after_exit_past_64k_read_budget() {
        let root = temp_dir("drain-after-exit");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home, std::process::id() as i32);
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        // Use a pre-populated regular file instead of an OS pipe + writer thread: Linux/macOS
        // default pipe capacity (<= 64 KiB) is at most TERMINAL_READ_BUDGET, so writing
        // TERMINAL_READ_BUDGET + 512 bytes from a background thread and joining after a single
        // nonblocking poll_exits() deadlocks whenever poll_exits() runs before the writer fills
        // the pipe. Reading from a regular file is deterministic, zero-thread, and zero-sleep.
        let payload_len = TERMINAL_READ_BUDGET + 512;
        let mut payload = Vec::with_capacity(payload_len);
        payload.resize(TERMINAL_READ_BUDGET, b'B');
        payload.extend(std::iter::repeat_n(b'C', 508));
        payload.extend_from_slice(b"TAIL");
        let payload_path = root.join("post-exit-output.bin");
        fs::write(&payload_path, &payload).unwrap();

        // Check 1 (streaming fairness contrast): while a terminal is still running, one
        // on_pipe_ready() call stays bounded to TERMINAL_READ_BUDGET and leaves the rest open.
        tm.key_to_id.insert(2, "term-stream".into());
        tm.terminals.insert(
            "term-stream".into(),
            TerminalEntry {
                key: 2,
                pid: 999_002,
                pgid: 999_002,
                pipe: Some(fs::File::open(&payload_path).unwrap()),
                output: TerminalOutputRing::new(MAX_TERMINAL_OUTPUT_BYTES),
                exit_status: None,
                waiters: Vec::new(),
                force_kill_at: None,
                watching_exit: false,
                pgid_dead: false,
            },
        );
        tm.on_pipe_ready(2);
        {
            let stream_entry = tm.terminals.get("term-stream").unwrap();
            assert_eq!(
                stream_entry.output.as_string().len(),
                TERMINAL_READ_BUDGET,
                "streaming read must stay bounded to TERMINAL_READ_BUDGET"
            );
            assert!(
                stream_entry.pipe.is_some(),
                "streaming read must leave remaining bytes for the next tick"
            );
        }

        // Check 2 (post-exit full drain invariant): poll_exits() must drain past 64 KiB to EOF
        // in one shot before terminal/output is ever called.
        let pid = 999_001;
        mgr.reg.record_exit(pid, 0);
        tm.key_to_id.insert(1, "term-1".into());
        tm.terminals.insert(
            "term-1".into(),
            TerminalEntry {
                key: 1,
                pid,
                pgid: pid,
                pipe: Some(fs::File::open(&payload_path).unwrap()),
                output: TerminalOutputRing::new(MAX_TERMINAL_OUTPUT_BYTES),
                exit_status: None,
                waiters: vec![HostCallId(10)],
                force_kill_at: None,
                watching_exit: false,
                pgid_dead: false,
            },
        );
        let resolved = tm.poll_exits(&mgr.reg, Instant::now());
        assert_eq!(resolved.len(), 1);
        {
            let entry = tm.terminals.get("term-1").unwrap();
            assert!(
                entry.pipe.is_none(),
                "poll_exits must drain the pipe to EOF in a single pass"
            );
            let drained = entry.output.as_string();
            assert_eq!(
                drained.len(),
                payload_len,
                "poll_exits must drain past 64 KiB read budget"
            );
            assert!(
                drained.ends_with("TAIL"),
                "trailing bytes must not be dropped"
            );
        }

        // Check 3 (RPC response): terminal/output returns the full drained tail and exitStatus.
        let out = tm
            .handle_call(
                HostCallId(11),
                "terminal/output",
                &json!({ "terminalId": "term-1" }),
                &mgr.reg,
                &mb,
                None,
            )
            .immediate
            .unwrap();
        match out {
            HostCallResult::Ok(v) => {
                let s = v["output"].as_str().unwrap();
                assert_eq!(s.len(), payload_len, "must drain past 64 KiB read budget");
                assert!(s.ends_with("TAIL"), "trailing bytes must not be dropped");
                assert_eq!(v["exitStatus"]["exitCode"], 0);
            }
            other => panic!("{other:?}"),
        }
        tm.shutdown_all(&mgr.reg);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_output_bounds_json_escaped_and_invalid_utf8_payloads() {
        let root = temp_dir("json-bound");
        let cwd = root.join("work");
        let pa_home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&pa_home).unwrap();
        let mgr = Manager::new(pa_home, std::process::id() as i32);
        mgr.start_background_tasks();
        let mb = Arc::new(DriverMailbox::new());
        let mut tm = TerminalManager::new(policy_for(&cwd, false), None);

        // Plain 4 MiB ASCII is returned untouched with truncated = false.
        let plain = "A".repeat(MAX_TERMINAL_OUTPUT_BYTES);
        let (out_plain, trunc_plain) =
            truncate_tail_for_json(plain.clone(), MAX_TERMINAL_OUTPUT_BYTES);
        assert!(!trunc_plain);
        assert_eq!(out_plain, plain);

        // 4 MiB of ANSI ESC (6x JSON expansion), quotes/backslashes (2x), and invalid UTF-8 0xFF
        // (3x replacement char) all bound their JSON-escaped body <= MAX_TERMINAL_OUTPUT_BYTES.
        for (idx, (fill, tag)) in [
            (b'\x1b', "ESC_TAIL"),
            (b'"', "QUOTE_TAIL"),
            (b'\\', "SLASH_TAIL"),
            (0xFF, "UTF8_TAIL"),
        ]
        .into_iter()
        .enumerate()
        {
            let tid = format!("term-bound-{idx}");
            let mut ring = TerminalOutputRing::new(MAX_TERMINAL_OUTPUT_BYTES);
            let mut buf = vec![fill; MAX_TERMINAL_OUTPUT_BYTES];
            buf.extend_from_slice(tag.as_bytes());
            ring.push(&buf);
            tm.terminals.insert(
                tid.clone(),
                TerminalEntry {
                    key: idx as u64 + 1,
                    pid: 999_100 + idx as i32,
                    pgid: 999_100 + idx as i32,
                    pipe: None,
                    output: ring,
                    exit_status: Some(TerminalExitStatus::from_wait_code(0)),
                    waiters: Vec::new(),
                    force_kill_at: None,
                    watching_exit: false,
                    pgid_dead: true,
                },
            );
            let res = tm
                .handle_call(
                    HostCallId(100 + idx as u64),
                    "terminal/output",
                    &json!({ "terminalId": tid }),
                    &mgr.reg,
                    &mb,
                    None,
                )
                .immediate
                .unwrap();
            match res {
                HostCallResult::Ok(v) => {
                    let s = v["output"].as_str().unwrap();
                    let escaped_len = serde_json::to_string(s).unwrap().len() - 2;
                    assert!(
                        escaped_len <= MAX_TERMINAL_OUTPUT_BYTES,
                        "{tag}: escaped len {escaped_len} exceeded {MAX_TERMINAL_OUTPUT_BYTES}"
                    );
                    assert_eq!(v["truncated"], true, "{tag}: must report truncated");
                    assert!(s.ends_with(tag), "{tag}: must preserve trailing sentinel");
                }
                other => panic!("{tag}: unexpected {other:?}"),
            }
        }
        tm.shutdown_all(&mgr.reg);
        let _ = fs::remove_dir_all(&root);
    }
}
