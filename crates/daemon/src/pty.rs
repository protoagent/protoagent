use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

/// Живой PTY-процесс сессии.
pub struct PtyChild {
    pub pid: i32,
    terminate: Box<dyn Fn() + Send + Sync>,
    force_kill: Box<dyn Fn() + Send + Sync>,
    pub done: Arc<std::sync::atomic::AtomicBool>,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
}

impl PtyChild {
    /// Запуск `sh -c <cmd_line>` в PTY. portable-pty делает setsid +
    /// controlling terminal → группа процессов ребёнка = его pid.
    pub fn spawn(
        cmd_line: &str,
        workdir: &str,
        env: &BTreeMap<String, String>,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<Arc<Self>> {
        let system = native_pty_system();
        let pair = system.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let mut cmd = CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg(cmd_line);
        cmd.cwd(workdir);
        // агент — самостоятельная сессия, не дочерняя той, что запустила демон
        for k in protoagent_protocol::foreign_session_vars() {
            cmd.env_remove(k);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }

        let child = pair.slave.spawn_command(cmd)?;
        let pid = child.process_id().unwrap_or(0) as i32;
        drop(pair.slave);

        let writer = pair.master.take_writer()?;

        // the group first, then the rest of the session: descendants that moved to their own
        // process group (shell job control) or launchd-orphaned ones (no subreaper on macOS)
        // keep the session id of the leader
        let signal = move |sig: nix::sys::signal::Signal| {
            if pid > 0 {
                let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), sig);
                for m in protoagent_sys::session_members(pid) {
                    let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(m), sig);
                }
            }
        };
        let terminate = Box::new(move || signal(nix::sys::signal::SIGTERM));
        let force_kill = Box::new(move || signal(nix::sys::signal::SIGKILL));

        Ok(Arc::new(Self {
            pid,
            terminate,
            force_kill,
            done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
        }))
    }

    pub fn write(&self, data: &[u8]) -> std::io::Result<()> {
        self.writer.lock().unwrap().write_all(data)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.master.lock().unwrap().resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
    }

    pub fn take_reader(&self) -> std::io::Result<Box<dyn Read + Send>> {
        self.master
            .lock()
            .unwrap()
            .try_clone_reader()
            .map_err(std::io::Error::other)
    }

    pub fn terminate(&self) {
        (self.terminate)();
    }

    pub fn kill(&self) {
        (self.force_kill)();
    }
}
