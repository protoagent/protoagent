use crate::input::{InputPermit, InputQueue};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum bytes read from a single stderr pipe per `poll` turn, preventing a noisy child from
/// starving other sessions or delaying new registrations.
const STDERR_READ_BUDGET: usize = 64 * 1024;

/// Size of the bounded registration queue feeding the global `stderr-mux` thread.
const STDERR_MUX_QUEUE_CAP: usize = 1024;

/// Sets `O_NONBLOCK` on `fd` via safe `nix::fcntl::fcntl`.
pub(crate) fn set_nonblocking(fd: &impl AsRawFd) -> std::io::Result<()> {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    let raw = fd.as_raw_fd();
    let flags = OFlag::from_bits_retain(fcntl(raw, FcntlArg::F_GETFL)?);
    fcntl(raw, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

/// The daemon's end of a PTY or of a stdin pipe. Non-blocking underneath, waiting in `poll`:
/// on Linux a write blocked on a full PTY is not woken when the last process on the other side
/// goes away, and a process that outlives its session may hold either end open, so the writer
/// thread of an agent that never read its input would stay forever. The flag belongs to the
/// open file, which the reader and the writer of a PTY share: both go through here.
struct PolledIo(std::fs::File);

impl PolledIo {
    fn new(fd: OwnedFd) -> anyhow::Result<Self> {
        set_nonblocking(&fd)?;
        Ok(Self(fd.into()))
    }

    fn of_pty(master: &(dyn MasterPty + Send)) -> anyhow::Result<Self> {
        let fd = (master.as_raw_fd()).ok_or_else(|| anyhow::anyhow!("the PTY has no fd"))?;
        // SAFETY: `master` owns `fd` and is borrowed for this whole function, so the fd is open
        // while it is duplicated.
        let fd = unsafe { BorrowedFd::borrow_raw(fd) };
        Self::new(fd.try_clone_to_owned()?)
    }

    fn into_file(self) -> std::fs::File {
        self.0
    }

    /// Waits until the file is ready for `event`, or for `timeout`; true if the other side is
    /// closed.
    fn wait(
        &self,
        event: nix::poll::PollFlags,
        timeout: nix::poll::PollTimeout,
    ) -> std::io::Result<bool> {
        use nix::poll::{poll, PollFd, PollFlags};
        let mut fds = [PollFd::new(self.0.as_fd(), event)];
        match poll(&mut fds, timeout) {
            Ok(_) | Err(nix::errno::Errno::EINTR) => {}
            Err(e) => return Err(e.into()),
        }
        let got = fds[0].revents().unwrap_or(PollFlags::empty());
        if got.contains(PollFlags::POLLNVAL) {
            // the fd is open, so this `poll` does not take a PTY: retry at a pace, do not spin
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(got.intersects(PollFlags::POLLHUP | PollFlags::POLLERR))
    }
}

impl Read for PolledIo {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.0.read(buf) {
                // after a hangup the read itself reports the end, once the output is drained
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.wait(nix::poll::PollFlags::POLLIN, nix::poll::PollTimeout::NONE)?
                }
                res => return res,
            };
        }
    }
}

/// A signal sender of the session's processes.
type Signal = Box<dyn Fn() + Send + Sync>;

/// Live PTY process of a session.
pub struct PtyChild {
    pub pid: i32,
    terminate: Signal,
    force_kill: Signal,
    /// the reader saw EOF and the session is finalized (`set_done`, `wait_done`)
    done: (
        crate::lock_order::Ranked<bool, { crate::lock_order::SIGNAL }>,
        std::sync::Condvar,
    ),
    input: InputQueue,
    io: Io,
}

/// Where the output comes from: a PTY, or the stdout pipe of a headless (stream-json) agent.
enum Io {
    Pty(Mutex<Box<dyn MasterPty + Send>>),
    /// taken by the one reader
    Pipe(Mutex<Option<std::process::ChildStdout>>),
}

/// Sends `sig` to the process group leader `pid` and any pre-collected session `members`.
fn signal_group_and_members(pid: i32, members: &[i32], sig: nix::sys::signal::Signal) {
    if pid > 0 {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), sig);
        for &m in members {
            let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(m), sig);
        }
    }
}

/// The process signals of a session leader that runs in its own session (`setsid`).
fn signals(pid: i32) -> (Signal, Signal) {
    // the group first, then the rest of the session: descendants that moved to their own
    // process group (shell job control) or launchd-orphaned ones (no subreaper on macOS)
    // keep the session id of the leader
    let signal = move |sig: nix::sys::signal::Signal| {
        if pid > 0 {
            let members = protoagent_sys::session_members(pid);
            signal_group_and_members(pid, &members, sig);
        }
    };
    (
        Box::new(move || signal(nix::sys::signal::SIGTERM)),
        Box::new(move || signal(nix::sys::signal::SIGKILL)),
    )
}

impl PtyChild {
    /// Launches `sh -c <cmd_line>` in a PTY. portable-pty sets up setsid +
    /// controlling terminal → the child's process group equals its pid.
    pub fn spawn(
        cmd_line: &str,
        workdir: &str,
        env: &BTreeMap<String, String>,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<Arc<Self>> {
        Self::spawn_with_sandbox(cmd_line, workdir, env, cols, rows, None)
    }

    /// Launches `sh -c <cmd_line>` in a PTY, optionally wrapped in `sandbox` with a secret-free
    /// environment allowlist.
    pub fn spawn_with_sandbox(
        cmd_line: &str,
        workdir: &str,
        env: &BTreeMap<String, String>,
        cols: u16,
        rows: u16,
        sandbox: Option<&protoagent_sys::sandbox::SandboxPolicy>,
    ) -> anyhow::Result<Arc<Self>> {
        let system = native_pty_system();
        let pair = system.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let mut cmd = if let Some(policy) = sandbox {
            let mut extra: Vec<(String, String)> =
                env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            extra.push(("TERM".into(), "xterm-256color".into()));
            extra.push(("COLORTERM".into(), "truecolor".into()));
            let wrapped = protoagent_sys::sandbox::wrap_shell_command(policy, cmd_line, &extra)?;
            let mut c = CommandBuilder::new(&wrapped.program);
            c.args(&wrapped.args);
            c.cwd(workdir);
            c.env_clear();
            for (k, v) in &wrapped.env {
                c.env(k, v);
            }
            c
        } else {
            let mut c = CommandBuilder::new("sh");
            c.arg("-c");
            c.arg(cmd_line);
            c.cwd(workdir);
            // the agent is an independent session, not a child of the one that started the daemon
            for k in protoagent_protocol::foreign_session_vars() {
                c.env_remove(k);
            }
            // the agent's terminal is protoagent's widget (xterm, true colour), not whatever the
            // daemon was started from; a Finder launch has no TERM at all and agents drop colour
            c.env("TERM", "xterm-256color");
            c.env("COLORTERM", "truecolor");
            for (k, v) in env {
                c.env(k, v);
            }
            c
        };
        let _ = &mut cmd;

        let child = pair.slave.spawn_command(cmd)?;
        let pid = child.process_id().unwrap_or(0) as i32;
        drop(pair.slave);

        let writer = PolledIo::of_pty(&*pair.master)?.into_file();
        let (terminate, force_kill) = signals(pid);
        Ok(Arc::new(Self {
            pid,
            terminate,
            force_kill,
            done: Default::default(),
            input: InputQueue::new(writer),
            io: Io::Pty(Mutex::new(pair.master)),
        }))
    }

    /// `sh -c <cmd_line>` with stdin/stdout pipes: a headless agent speaks NDJSON, and a PTY
    /// would echo its input and turn `\n` into `\r\n`. Its own session, like a PTY child.
    /// Each line of its stderr, apart from the NDJSON, goes to `on_stderr` via the shared
    /// `stderr-mux` thread until the agent closes it.
    pub fn spawn_pipes(
        cmd_line: &str,
        workdir: &str,
        env: &BTreeMap<String, String>,
        on_stderr: impl FnMut(&[u8]) + Send + 'static,
    ) -> anyhow::Result<Arc<Self>> {
        Self::spawn_pipes_with_sandbox(cmd_line, workdir, env, None, on_stderr)
    }

    pub fn spawn_pipes_with_sandbox(
        cmd_line: &str,
        workdir: &str,
        env: &BTreeMap<String, String>,
        sandbox: Option<&protoagent_sys::sandbox::SandboxPolicy>,
        on_stderr: impl FnMut(&[u8]) + Send + 'static,
    ) -> anyhow::Result<Arc<Self>> {
        use std::os::unix::process::CommandExt;
        let mut cmd = if let Some(policy) = sandbox {
            let extra: Vec<(String, String)> =
                env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let wrapped = protoagent_sys::sandbox::wrap_shell_command(policy, cmd_line, &extra)?;
            let mut c = wrapped.to_command(workdir);
            c.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            c
        } else {
            // Long-lived unsandboxed headless session child: spawned with `setsid()` and reaped by
            // the daemon's unified reaper thread (must not use `spawn_own`; sandboxed sessions use
            // `SandboxedCommand::to_command`).
            #[allow(clippy::disallowed_methods)]
            let mut c = std::process::Command::new("sh");
            c.arg("-c")
                .arg(cmd_line)
                .current_dir(workdir)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            for k in protoagent_protocol::foreign_session_vars() {
                c.env_remove(k);
            }
            c.envs(env);
            c
        };
        // SAFETY: setsid is async-signal-safe and the closure touches no other state; it runs
        // in the forked child before exec. Without it the child shares the daemon's session
        // and `session_members` in `signals` would reach the daemon.
        unsafe {
            cmd.pre_exec(|| {
                nix::unistd::setsid()
                    .map(|_| ())
                    .map_err(std::io::Error::from)
            });
        }
        let mut child = cmd.spawn()?;
        let pid = child.id() as i32;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdin = PolledIo::new(stdin.into())?.into_file();
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        global_stderr_mux()?.register(stderr, on_stderr)?;
        // the registry reaps the pid (`wait_exit`); dropping `child` does not wait on it
        drop(child);
        let (terminate, force_kill) = signals(pid);
        Ok(Arc::new(Self {
            pid,
            terminate,
            force_kill,
            done: Default::default(),
            input: InputQueue::new(stdin),
            io: Io::Pipe(Mutex::new(Some(stdout))),
        }))
    }

    /// Closes a pipe stdin: end of input is how a headless agent exits cleanly (it flushes
    /// its transcript first). What is queued is written first. False for a PTY, which keeps
    /// its input.
    pub fn close_input(&self) -> bool {
        match self.io {
            Io::Pty(_) => false,
            Io::Pipe(_) => {
                self.input.close();
                true
            }
        }
    }

    pub fn set_done(&self) {
        *self.done.0.lock().unwrap() = true;
        self.done.1.notify_all();
    }

    /// Waits up to `timeout` for `set_done`; true once it happened.
    pub fn wait_done(&self, timeout: std::time::Duration) -> bool {
        let done = self.done.0.lock().unwrap();
        *done
            .wait_timeout_while(&self.done.1, timeout, |d| !*d)
            .unwrap()
            .0
    }

    pub fn is_done(&self) -> bool {
        *self.done.0.lock().unwrap()
    }

    /// Room for `len` bytes of input, see [`InputQueue::reserve`]: for a caller that records
    /// the input before the agent can react to it.
    pub fn reserve_input(&self, len: usize) -> std::io::Result<InputPermit<'_>> {
        self.input.reserve(len)
    }

    /// Room for `len` bytes of input capped at `cap` (clamped to `MAX_QUEUED_INPUT`), see
    /// [`InputQueue::reserve_up_to`].
    pub fn reserve_input_up_to(&self, len: usize, cap: usize) -> std::io::Result<InputPermit<'_>> {
        self.input.reserve_up_to(len, cap)
    }

    /// Timestamp when stdin first stalled on `WouldBlock`, or `None` if draining normally.
    pub fn input_stalled_since(&self) -> Option<std::time::Instant> {
        self.input.stalled_since()
    }

    /// Bytes currently reserved, queued, or being written to this child's stdin.
    pub fn input_queued_bytes(&self) -> usize {
        self.input.queued_bytes()
    }

    /// Queues `data` for the agent without waiting for it to read: `WouldBlock` if it is too
    /// far behind. An agent that died is reported by a later call, not by this one.
    pub fn write(&self, data: &[u8]) -> std::io::Result<()> {
        self.reserve_input(data.len())?.send(data)
    }

    /// A pipe has no window size: a no-op there.
    pub fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        match &self.io {
            Io::Pty(m) => m.lock().unwrap().resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            }),
            Io::Pipe(_) => Ok(()),
        }
    }

    /// The output stream; a pipe's is given out once.
    pub fn take_reader(&self) -> std::io::Result<Box<dyn Read + Send>> {
        match &self.io {
            Io::Pty(m) => match PolledIo::of_pty(&**m.lock().unwrap()) {
                Ok(io) => Ok(Box::new(io)),
                Err(e) => Err(std::io::Error::other(e)),
            },
            Io::Pipe(p) => match p.lock().unwrap().take() {
                Some(out) => Ok(Box::new(out)),
                None => Err(std::io::Error::other("the stdout pipe is already taken")),
            },
        }
    }

    /// The non-blocking output file for multiplexed `poll` readers; a pipe's is given out once.
    pub fn take_reader_file(&self) -> std::io::Result<std::fs::File> {
        match &self.io {
            Io::Pty(m) => match PolledIo::of_pty(&**m.lock().unwrap()) {
                Ok(io) => Ok(io.into_file()),
                Err(e) => Err(std::io::Error::other(e)),
            },
            Io::Pipe(p) => match p.lock().unwrap().take() {
                Some(out) => {
                    let file = std::fs::File::from(OwnedFd::from(out));
                    set_nonblocking(&file)?;
                    Ok(file)
                }
                None => Err(std::io::Error::other("the stdout pipe is already taken")),
            },
        }
    }

    pub fn terminate(&self) {
        (self.terminate)();
    }

    pub fn terminate_with_members(&self, members: &[i32]) {
        signal_group_and_members(self.pid, members, nix::sys::signal::SIGTERM);
    }

    pub fn kill(&self) {
        (self.force_kill)();
    }

    pub fn kill_with_members(&self, members: &[i32]) {
        signal_group_and_members(self.pid, members, nix::sys::signal::SIGKILL);
    }
}

/// Upper bound on a single headless stderr line read into memory before truncation.
pub(crate) const MAX_STDERR_LINE: usize = 64 * 1024;

/// Incremental `\n`-delimited line buffer that caps each emitted line at `max_line` bytes and
/// discards the remainder of any oversized line without growing heap memory.
struct BoundedLineBuf {
    max_line: usize,
    line: Vec<u8>,
    discarding: bool,
}

impl BoundedLineBuf {
    fn new(max_line: usize) -> Self {
        Self {
            max_line,
            line: Vec::new(),
            discarding: false,
        }
    }

    fn feed(&mut self, mut buf: &[u8], on_line: &mut dyn FnMut(&[u8])) {
        while !buf.is_empty() {
            let nl = buf.iter().position(|&b| b == b'\n');
            let take = nl.map_or(buf.len(), |i| i + 1);
            let hit_nl = nl.is_some();
            if !self.discarding {
                let room = self.max_line.saturating_sub(self.line.len());
                if take <= room {
                    self.line.extend_from_slice(&buf[..take]);
                } else {
                    self.line.extend_from_slice(&buf[..room]);
                    self.discarding = true;
                }
            }
            buf = &buf[take..];
            if hit_nl {
                if self.discarding && self.max_line > 0 {
                    if let Some(last) = self.line.last_mut() {
                        *last = b'\n';
                    }
                }
                if !self.line.is_empty() {
                    on_line(&self.line);
                    self.line.clear();
                }
                self.discarding = false;
            }
        }
    }

    fn finish(&mut self, on_line: &mut dyn FnMut(&[u8])) {
        if !self.line.is_empty() {
            on_line(&self.line);
            self.line.clear();
        }
        self.discarding = false;
    }
}

type StderrCallback = Box<dyn FnMut(&[u8]) + Send + 'static>;

struct StderrEntry {
    file: std::fs::File,
    buf: BoundedLineBuf,
    on_line: StderrCallback,
}

/// Multiplexes all headless child stderr pipes onto a single `"stderr-mux"` thread backed by
/// `nix::poll::poll` and a non-blocking wake pipe.
struct StderrMux {
    tx: crossbeam_channel::Sender<StderrEntry>,
    wake_tx: Mutex<std::io::PipeWriter>,
    max_line: usize,
    #[cfg(test)]
    active: Arc<std::sync::atomic::AtomicUsize>,
}

static STDERR_MUX: OnceLock<StderrMux> = OnceLock::new();

fn global_stderr_mux() -> anyhow::Result<&'static StderrMux> {
    if let Some(mux) = STDERR_MUX.get() {
        return Ok(mux);
    }
    static INIT: Mutex<()> = Mutex::new(());
    let _guard = INIT.lock().unwrap();
    if let Some(mux) = STDERR_MUX.get() {
        return Ok(mux);
    }
    let mux = StderrMux::start(MAX_STDERR_LINE)?;
    let _ = STDERR_MUX.set(mux);
    Ok(STDERR_MUX.get().expect("STDERR_MUX was just initialized"))
}

impl StderrMux {
    fn start(max_line: usize) -> std::io::Result<Self> {
        let (mut wake_rx, wake_tx) = std::io::pipe()?;
        set_nonblocking(&wake_rx)?;
        set_nonblocking(&wake_tx)?;
        let (tx, rx) = crossbeam_channel::bounded::<StderrEntry>(STDERR_MUX_QUEUE_CAP);
        #[cfg(test)]
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let active_loop = Arc::clone(&active);

        std::thread::Builder::new()
            .name("stderr-mux".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                Self::run(
                    &mut wake_rx,
                    rx,
                    #[cfg(test)]
                    active_loop,
                );
            })?;

        Ok(Self {
            tx,
            wake_tx: Mutex::new(wake_tx),
            max_line,
            #[cfg(test)]
            active,
        })
    }

    fn register(
        &self,
        fd: impl Into<OwnedFd>,
        on_line: impl FnMut(&[u8]) + Send + 'static,
    ) -> std::io::Result<()> {
        let file = std::fs::File::from(fd.into());
        set_nonblocking(&file)?;
        self.tx
            .send(StderrEntry {
                file,
                buf: BoundedLineBuf::new(self.max_line),
                on_line: Box::new(on_line),
            })
            .map_err(|_| std::io::Error::new(ErrorKind::BrokenPipe, "stderr-mux stopped"))?;
        self.wake();
        Ok(())
    }

    fn wake(&self) {
        let mut tx = self.wake_tx.lock().unwrap();
        loop {
            match tx.write(&[1]) {
                Ok(_) => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // WouldBlock means unread wake bytes are already queued; other errors mean the
                // mux thread has exited.
                Err(_) => return,
            }
        }
    }

    fn drain_wake(wake_rx: &mut std::io::PipeReader) {
        let mut discard = [0u8; 64];
        loop {
            match wake_rx.read(&mut discard) {
                Ok(0) => return,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return,
            }
        }
    }

    /// Reads up to `STDERR_READ_BUDGET` bytes from `entry`. Returns `false` once the pipe hits
    /// EOF or a fatal error and should be removed.
    fn read_entry(entry: &mut StderrEntry, scratch: &mut [u8]) -> bool {
        let mut budget = STDERR_READ_BUDGET;
        while budget > 0 {
            let len = scratch.len().min(budget);
            match entry.file.read(&mut scratch[..len]) {
                Ok(0) => {
                    entry.buf.finish(&mut *entry.on_line);
                    return false;
                }
                Ok(n) => {
                    entry.buf.feed(&scratch[..n], &mut *entry.on_line);
                    budget -= n;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(_) => {
                    entry.buf.finish(&mut *entry.on_line);
                    return false;
                }
            }
        }
        true
    }

    fn run(
        wake_rx: &mut std::io::PipeReader,
        rx: crossbeam_channel::Receiver<StderrEntry>,
        #[cfg(test)] active: Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
        let mut entries: Vec<StderrEntry> = Vec::new();
        let mut scratch = [0u8; 8192];
        let mut ready: Vec<(usize, bool)> = Vec::new();
        let mut disconnected = false;

        loop {
            let wake_ready;
            ready.clear();
            {
                let mut fds = Vec::with_capacity(1 + entries.len());
                fds.push(PollFd::new(wake_rx.as_fd(), PollFlags::POLLIN));
                for entry in &entries {
                    fds.push(PollFd::new(entry.file.as_fd(), PollFlags::POLLIN));
                }
                match poll(&mut fds, PollTimeout::NONE) {
                    Ok(_) => {}
                    Err(nix::errno::Errno::EINTR) => continue,
                    Err(nix::errno::Errno::ENOMEM) => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                }
                wake_ready = fds[0].revents().is_some_and(|r| {
                    r.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
                });
                for (idx, fd) in fds[1..].iter().enumerate() {
                    if let Some(rev) = fd.revents() {
                        if rev.contains(PollFlags::POLLNVAL) {
                            ready.push((idx, true));
                        } else if rev
                            .intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
                        {
                            ready.push((idx, false));
                        }
                    }
                }
            }

            // Iterate in reverse so `swap_remove` never invalidates earlier indices.
            for (idx, invalid) in ready.iter().copied().rev() {
                let keep = if invalid {
                    let entry = &mut entries[idx];
                    entry.buf.finish(&mut *entry.on_line);
                    false
                } else {
                    Self::read_entry(&mut entries[idx], &mut scratch)
                };
                if !keep {
                    entries.swap_remove(idx);
                    #[cfg(test)]
                    active.store(entries.len(), std::sync::atomic::Ordering::Release);
                }
            }

            if wake_ready {
                Self::drain_wake(wake_rx);
                loop {
                    match rx.try_recv() {
                        Ok(entry) => {
                            entries.push(entry);
                            #[cfg(test)]
                            active.store(entries.len(), std::sync::atomic::Ordering::Release);
                        }
                        Err(crossbeam_channel::TryRecvError::Empty) => break,
                        Err(crossbeam_channel::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
            }

            if disconnected && entries.is_empty() {
                break;
            }
        }
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.active.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Reads `\n`-delimited lines from `r`, capping each emitted slice at `max_line` bytes and
/// discarding the remainder of any oversized line without growing heap memory.
#[cfg(test)]
pub(crate) fn read_bounded_lines<R: Read>(r: R, max_line: usize, mut on_line: impl FnMut(&[u8])) {
    use std::io::BufRead;
    let mut br = std::io::BufReader::new(r);
    let mut line_buf = BoundedLineBuf::new(max_line);
    loop {
        let buf = match br.fill_buf() {
            Ok([]) => break,
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let n = buf.len();
        line_buf.feed(buf, &mut on_line);
        br.consume(n);
    }
    line_buf.finish(&mut on_line);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(env: &[(&str, &str)]) -> String {
        let env = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let child = PtyChild::spawn("printf '%s|%s' \"$TERM\" \"$COLORTERM\"", "/", &env, 80, 24)
            .expect("spawn sh in a pty");
        let mut r = child.take_reader().expect("pty reader");
        let mut out = String::new();
        let mut buf = [0u8; 256];
        // the master read fails (EIO) once the child has exited
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        out
    }

    /// A pipe child reads what is written, its output is plain `\n`, and closing the input
    /// ends it (how a headless agent stops cleanly).
    #[test]
    fn a_pipe_child_ends_when_its_input_closes() {
        let child = PtyChild::spawn_pipes("cat", "/", &BTreeMap::new(), |_| {}).expect("spawn cat");
        let sid = nix::unistd::getsid(Some(nix::unistd::Pid::from_raw(child.pid))).unwrap();
        assert_eq!(sid.as_raw(), child.pid, "its own session");
        let mut r = child.take_reader().expect("stdout");
        assert!(child.take_reader().is_err(), "one reader only");
        child.write(b"{\"type\":\"user\"}\n").unwrap();
        assert!(child.close_input());
        assert!(child.write(b"x").is_err());
        let mut out = String::new();
        r.read_to_string(&mut out).unwrap();
        assert_eq!(out, "{\"type\":\"user\"}\n");
    }

    /// An agent that never reads: neither the write nor closing the input waits for it, and
    /// its death ends the writer thread (which is what turns later writes into `BrokenPipe`).
    #[test]
    fn a_deaf_child_blocks_no_caller_and_its_death_ends_the_writer() {
        use std::time::{Duration, Instant};
        let cmd = "stty raw -echo 2>/dev/null; echo ready; exec sleep 600";
        let env = BTreeMap::new();
        for child in [
            PtyChild::spawn(cmd, "/", &env, 80, 24).expect("pty child"),
            PtyChild::spawn_pipes(cmd, "/", &env, |_| {}).expect("pipe child"),
        ] {
            let mut r = child.take_reader().expect("reader");
            r.read_exact(&mut [0; 5]).expect("ready");
            // as in the daemon, someone always reads the output: macOS waits up to 60 s for
            // that before it closes the PTY of a dead process
            let output = std::thread::spawn(move || std::io::copy(&mut r, &mut std::io::sink()));
            let t0 = Instant::now();
            child.write(&vec![b'x'; 1 << 20]).unwrap();
            child.write(b"queued behind it").unwrap();
            child.close_input();
            assert!(t0.elapsed() < Duration::from_secs(1), "a caller waited");

            child.kill();
            let t0 = Instant::now();
            // the thread holds the other reference to the queue until it ends
            while child.input.alive()() > 1 {
                assert!(t0.elapsed() < Duration::from_secs(5), "the writer leaked");
                std::thread::sleep(Duration::from_millis(5));
            }
            while !output.is_finished() {
                assert!(t0.elapsed() < Duration::from_secs(5), "the reader leaked");
                std::thread::sleep(Duration::from_millis(5));
            }
            let late = child.write(b"x").unwrap_err();
            assert_eq!(late.kind(), std::io::ErrorKind::BrokenPipe);
        }
    }

    /// Processes can outlive their session and keep the other end open: the writer that waits
    /// for them to read ends with the session all the same.
    #[test]
    fn the_writer_ends_with_the_session_even_if_a_process_stays() {
        use std::time::{Duration, Instant};
        let cmd = "stty raw -echo 2>/dev/null; echo ready; exec sleep 600";
        let env = BTreeMap::new();
        for child in [
            PtyChild::spawn(cmd, "/", &env, 80, 24).expect("pty child"),
            PtyChild::spawn_pipes(cmd, "/", &env, |_| {}).expect("pipe child"),
        ] {
            let mut r = child.take_reader().expect("reader");
            r.read_exact(&mut [0; 5]).expect("ready");
            child.write(&vec![b'x'; 1 << 20]).unwrap();
            let (pid, alive) = (child.pid, child.input.alive());
            drop(child);
            let t0 = Instant::now();
            while alive() > 0 {
                assert!(t0.elapsed() < Duration::from_secs(5), "the writer leaked");
                std::thread::sleep(Duration::from_millis(5));
            }
            let pid = nix::unistd::Pid::from_raw(pid);
            nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).expect("still runs");
        }
    }

    #[test]
    fn agents_get_a_colour_terminal() {
        assert!(output(&[]).contains("xterm-256color|truecolor"));
        assert!(output(&[("TERM", "dumb"), ("COLORTERM", "")]).contains("dumb|"));
    }

    #[test]
    fn read_bounded_lines_caps_newline_less_flood() {
        let input = vec![b'x'; 256 * 1024];
        let mut lines = Vec::new();
        read_bounded_lines(input.as_slice(), 1024, |l| lines.push(l.to_vec()));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].len(), 1024);
    }

    #[test]
    fn read_bounded_lines_recovers_after_oversized_line() {
        let mut input = vec![b'x'; 256 * 1024];
        input.push(b'\n');
        input.extend_from_slice(b"after\n");
        let mut lines = Vec::new();
        read_bounded_lines(input.as_slice(), 1024, |l| lines.push(l.to_vec()));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].len(), 1024);
        assert_eq!(lines[0].last(), Some(&b'\n'));
        assert_eq!(lines[1], b"after\n");
    }

    #[test]
    fn stderr_mux_handles_concurrent_pipes_truncation_trailing_eof_and_cleanup() {
        use std::time::{Duration, Instant};

        struct DropNotify(crossbeam_channel::Sender<()>);
        impl Drop for DropNotify {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }

        let mux = StderrMux::start(MAX_STDERR_LINE).expect("start stderr-mux");
        let mut handles = Vec::new();
        let mut results = Vec::new();

        // Pipe 0: multiple complete lines across writes, plus a trailing line without newline.
        let (r0, mut w0) = std::io::pipe().expect("pipe 0");
        let (tx0, rx0) = crossbeam_channel::unbounded();
        let (drop_tx0, drop_rx0) = crossbeam_channel::bounded(1);
        let guard0 = DropNotify(drop_tx0);
        mux.register(r0, move |line| {
            let _ = &guard0;
            let _ = tx0.send(line.to_vec());
        })
        .expect("register pipe 0");
        handles.push(std::thread::spawn(move || {
            w0.write_all(b"alpha\nbeta\n").expect("write p0a");
            std::thread::sleep(Duration::from_millis(10));
            w0.write_all(b"tail-no-nl").expect("write p0b");
        }));
        results.push((rx0, drop_rx0));

        // Pipe 1: oversized line exceeding MAX_STDERR_LINE followed by a normal line.
        let (r1, mut w1) = std::io::pipe().expect("pipe 1");
        let (tx1, rx1) = crossbeam_channel::unbounded();
        let (drop_tx1, drop_rx1) = crossbeam_channel::bounded(1);
        let guard1 = DropNotify(drop_tx1);
        mux.register(r1, move |line| {
            let _ = &guard1;
            let _ = tx1.send(line.to_vec());
        })
        .expect("register pipe 1");
        handles.push(std::thread::spawn(move || {
            let mut flood = vec![b'z'; MAX_STDERR_LINE + 16 * 1024];
            flood.push(b'\n');
            flood.extend_from_slice(b"after-flood\n");
            w1.write_all(&flood).expect("write p1");
        }));
        results.push((rx1, drop_rx1));

        // Pipe 2: oversized newline-less EOF flood truncated cleanly to MAX_STDERR_LINE.
        let (r2, mut w2) = std::io::pipe().expect("pipe 2");
        let (tx2, rx2) = crossbeam_channel::unbounded();
        let (drop_tx2, drop_rx2) = crossbeam_channel::bounded(1);
        let guard2 = DropNotify(drop_tx2);
        mux.register(r2, move |line| {
            let _ = &guard2;
            let _ = tx2.send(line.to_vec());
        })
        .expect("register pipe 2");
        handles.push(std::thread::spawn(move || {
            let flood = vec![b'q'; MAX_STDERR_LINE + 8 * 1024];
            w2.write_all(&flood).expect("write p2");
        }));
        results.push((rx2, drop_rx2));

        for h in handles {
            h.join().expect("writer thread");
        }

        let timeout = Duration::from_secs(5);
        for (idx, (_, drop_rx)) in results.iter().enumerate() {
            drop_rx
                .recv_timeout(timeout)
                .unwrap_or_else(|_| panic!("pipe {idx} entry was not dropped on EOF"));
        }

        let p0: Vec<Vec<u8>> = results[0].0.try_iter().collect();
        assert_eq!(
            p0,
            vec![
                b"alpha\n".to_vec(),
                b"beta\n".to_vec(),
                b"tail-no-nl".to_vec()
            ]
        );

        let p1: Vec<Vec<u8>> = results[1].0.try_iter().collect();
        assert_eq!(p1.len(), 2);
        assert_eq!(p1[0].len(), MAX_STDERR_LINE);
        assert_eq!(p1[0].last(), Some(&b'\n'));
        assert!(p1[0][..MAX_STDERR_LINE - 1].iter().all(|&b| b == b'z'));
        assert_eq!(p1[1], b"after-flood\n");

        let p2: Vec<Vec<u8>> = results[2].0.try_iter().collect();
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].len(), MAX_STDERR_LINE);
        assert!(p2[0].iter().all(|&b| b == b'q'));

        let deadline = Instant::now() + timeout;
        while mux.active_count() != 0 {
            assert!(Instant::now() < deadline, "active entries did not reach 0");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
