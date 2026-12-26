use crate::input::{InputPermit, InputQueue};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex};

/// How long a write waits for room before it returns `WouldBlock`, for the writer thread to
/// check that the session still runs.
const WRITE_WAIT_MS: u16 = 1000;

/// The daemon's end of a PTY or of a stdin pipe. Non-blocking underneath, waiting in `poll`:
/// on Linux a write blocked on a full PTY is not woken when the last process on the other side
/// goes away, and a process that outlives its session may hold either end open, so the writer
/// thread of an agent that never read its input would stay forever. The flag belongs to the
/// open file, which the reader and the writer of a PTY share: both go through here.
struct PolledIo(std::fs::File);

impl PolledIo {
    fn new(fd: OwnedFd) -> anyhow::Result<Self> {
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        let flags = OFlag::from_bits_retain(fcntl(fd.as_raw_fd(), FcntlArg::F_GETFL)?);
        fcntl(fd.as_raw_fd(), FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        Ok(Self(fd.into()))
    }

    fn of_pty(master: &(dyn MasterPty + Send)) -> anyhow::Result<Self> {
        let fd = (master.as_raw_fd()).ok_or_else(|| anyhow::anyhow!("the PTY has no fd"))?;
        // SAFETY: `master` owns `fd` and is borrowed for this whole function, so the fd is open
        // while it is duplicated.
        let fd = unsafe { BorrowedFd::borrow_raw(fd) };
        Self::new(fd.try_clone_to_owned()?)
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

impl Write for PolledIo {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.write(buf) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            res => return res,
        }
        if self.wait(nix::poll::PollFlags::POLLOUT, WRITE_WAIT_MS.into())? {
            return Err(ErrorKind::BrokenPipe.into());
        }
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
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

        let writer = Box::new(PolledIo::of_pty(&*pair.master)?);
        let (terminate, force_kill) = signals(pid);
        Ok(Arc::new(Self {
            pid,
            terminate,
            force_kill,
            done: Default::default(),
            input: InputQueue::new(writer, format!("in-{pid}")),
            io: Io::Pty(Mutex::new(pair.master)),
        }))
    }

    /// `sh -c <cmd_line>` with stdin/stdout pipes: a headless agent speaks NDJSON, and a PTY
    /// would echo its input and turn `\n` into `\r\n`. Its own session, like a PTY child.
    /// Each line of its stderr, apart from the NDJSON, goes to `on_stderr` on a thread of its
    /// own until the agent closes it.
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
        mut on_stderr: impl FnMut(&[u8]) + Send + 'static,
    ) -> anyhow::Result<Arc<Self>> {
        use std::os::unix::process::CommandExt;
        let mut cmd = if let Some(policy) = sandbox {
            let extra: Vec<(String, String)> =
                env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let wrapped = protoagent_sys::sandbox::wrap_shell_command(policy, cmd_line, &extra)?;
            let mut c = std::process::Command::new(&wrapped.program);
            c.args(&wrapped.args)
                .current_dir(workdir)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .env_clear();
            for (k, v) in &wrapped.env {
                c.env(k, v);
            }
            c
        } else {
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
        let stdin = Box::new(PolledIo::new(stdin.into())?);
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        std::thread::Builder::new()
            .name(format!("stderr-{pid}"))
            .stack_size(512 * 1024)
            .spawn(move || {
                read_bounded_lines(stderr, MAX_STDERR_LINE, &mut on_stderr);
            })?;
        // the registry reaps the pid (`wait_exit`); dropping `child` does not wait on it
        drop(child);
        let (terminate, force_kill) = signals(pid);
        Ok(Arc::new(Self {
            pid,
            terminate,
            force_kill,
            done: Default::default(),
            input: InputQueue::new(stdin, format!("in-{pid}")),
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

/// Reads `\n`-delimited lines from `r`, capping each emitted slice at `max_line` bytes and
/// discarding the remainder of any oversized line without growing heap memory.
pub(crate) fn read_bounded_lines<R: Read>(r: R, max_line: usize, mut on_line: impl FnMut(&[u8])) {
    use std::io::BufRead;
    let mut br = std::io::BufReader::new(r);
    let mut line = Vec::new();
    let mut discarding = false;
    loop {
        let buf = match br.fill_buf() {
            Ok([]) => break,
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let nl = buf.iter().position(|&b| b == b'\n');
        let take = nl.map_or(buf.len(), |i| i + 1);
        let hit_nl = nl.is_some();
        if !discarding {
            let room = max_line.saturating_sub(line.len());
            if take <= room {
                line.extend_from_slice(&buf[..take]);
            } else {
                line.extend_from_slice(&buf[..room]);
                discarding = true;
            }
        }
        br.consume(take);
        if hit_nl {
            if discarding && max_line > 0 {
                if let Some(last) = line.last_mut() {
                    *last = b'\n';
                }
            }
            if !line.is_empty() {
                on_line(&line);
                line.clear();
            }
            discarding = false;
        }
    }
    if !line.is_empty() {
        on_line(&line);
    }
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
}
