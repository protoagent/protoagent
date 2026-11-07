use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

/// Живой PTY-процесс сессии.
pub struct PtyChild {
    pub pid: i32,
    terminate: Box<dyn Fn() + Send + Sync>,
    force_kill: Box<dyn Fn() + Send + Sync>,
    /// the reader saw EOF and the session is finalized (`set_done`, `wait_done`)
    done: (Mutex<bool>, std::sync::Condvar),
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
        // the agent's terminal is protoagent's widget (xterm, true colour), not whatever the
        // daemon was started from; a Finder launch has no TERM at all and agents drop colour
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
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
            done: Default::default(),
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
        }))
    }

    pub fn set_done(&self) {
        *self.done.0.lock().unwrap() = true;
        self.done.1.notify_all();
    }

    /// Waits up to `timeout` for `set_done`; true once it happened.
    pub fn wait_done(&self, timeout: std::time::Duration) -> bool {
        let done = self.done.0.lock().unwrap();
        *self
            .done
            .1
            .wait_timeout_while(done, timeout, |d| !*d)
            .unwrap()
            .0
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

    #[test]
    fn agents_get_a_colour_terminal() {
        assert!(output(&[]).contains("xterm-256color|truecolor"));
        assert!(output(&[("TERM", "dumb"), ("COLORTERM", "")]).contains("dumb|"));
    }
}
