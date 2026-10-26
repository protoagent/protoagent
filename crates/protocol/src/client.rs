//! Блокирующий клиент протокола (CLI и UI).

use super::{
    read_frame, read_json, write_frame, write_json, Hello, HelloAck, Request, Response,
    SessionInfo, PROTO_VERSION,
};
use anyhow::{bail, Context, Result};
use crossbeam_channel::Receiver;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

pub fn sock_path() -> PathBuf {
    if let Ok(v) = std::env::var("PROTOAGENT_HOME") {
        if !v.is_empty() {
            return PathBuf::from(v).join("daemon.sock");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".protoagent").join("daemon.sock")
}

fn daemon_pid_file() -> PathBuf {
    sock_path().with_file_name("daemon.pid")
}

/// pid живого демона из daemon.pid.
pub fn daemon_pid() -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(daemon_pid_file())
        .ok()?
        .trim()
        .parse()
        .ok()?;
    // зомби (вышел, но родитель ещё не собрал) — уже не демон
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let state = stat.rsplit_once(')')?.1.split_whitespace().next()?;
    (state != "Z").then_some(pid)
}

/// Демон работает на старом коде: его бинарь с тех пор пересобрали
/// (`/proc/<pid>/exe` → "… (deleted)"). Работает с демоном любой версии.
pub fn daemon_stale() -> bool {
    daemon_pid()
        .and_then(|pid| std::fs::read_link(format!("/proc/{pid}/exe")).ok())
        .is_some_and(|exe| exe.to_string_lossy().ends_with(" (deleted)"))
}

/// Запуск protoagentd, лежащего рядом с текущим бинарём (cli/ui).
/// Своя группа процессов — закрытие терминала/окна демон не задевает.
pub fn spawn_daemon() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?;
    let daemon_bin = exe.with_file_name("protoagentd");
    let home = sock_path().with_file_name("");
    std::fs::create_dir_all(&home)?;
    let err = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("daemon.err"))?;
    let mut cmd = std::process::Command::new(&daemon_bin);
    for k in super::foreign_session_vars() {
        cmd.env_remove(k); // демон, поднятый из агента, не должен нести его маркеры
    }
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(err)
        .process_group(0)
        .spawn()
        .with_context(|| format!("spawn {}", daemon_bin.display()))?;
    // мы родитель: соберём код выхода, иначе после рестарта висит зомби
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Подключение к демону; нет демона — поднимаем и ждём до 4с.
pub fn connect_or_spawn() -> Result<Connection> {
    if Connection::available() {
        return Connection::connect();
    }
    spawn_daemon()?;
    for _ in 0..40 {
        if Connection::available() {
            return Connection::connect();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    bail!("daemon did not start (see ~/.protoagent/daemon.err)")
}

/// Перезапуск демона: SIGTERM → он сохраняет running-сессии и гасит агентов →
/// новый демон поднимает их через resume (тот же session id, история в логе).
pub fn restart_daemon() -> Result<Connection> {
    if let Some(pid) = daemon_pid() {
        // SAFETY: kill takes plain integers; a stale pid at worst yields ESRCH, ignored here.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        // старые версии гасят сессии по одной, до 8с на каждую
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while daemon_pid() == Some(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if daemon_pid() == Some(pid) {
            bail!("daemon {pid} did not stop in 60s");
        }
    }
    // старый демон не удаляет сокет при выходе — иначе available() был бы ложно true
    let _ = std::fs::remove_file(sock_path());
    connect_or_spawn()
}

pub struct Connection {
    stream: UnixStream,
    next: u64,
}

impl Connection {
    pub fn available() -> bool {
        UnixStream::connect(sock_path()).is_ok()
    }

    pub fn connect() -> Result<Self> {
        let stream = UnixStream::connect(sock_path()).context("daemon connect")?;
        let mut conn = Connection { stream, next: 0 };
        let hello = Hello {
            proto: PROTO_VERSION,
            client: format!("cli/{}", env!("CARGO_PKG_VERSION")),
            auth: None,
        };
        write_json(&mut conn.stream, &hello)?;
        let ack: HelloAck = read_json(&mut conn.stream)?;
        if ack.proto != PROTO_VERSION {
            bail!("daemon proto {} != our {}", ack.proto, PROTO_VERSION);
        }
        Ok(conn)
    }

    fn send(&mut self, req: &Request) -> Result<u64> {
        self.next += 1;
        let id = self.next;
        let mut v = serde_json::to_value(req)?;
        v["id"] = serde_json::json!(id);
        write_frame(&mut self.stream, serde_json::to_vec(&v)?.as_slice(), false)?;
        Ok(id)
    }

    fn recv(&mut self, want_id: u64) -> Result<Response> {
        loop {
            let (_bin, payload) = read_frame(&mut self.stream)?;
            let resp: Response = match serde_json::from_slice(&payload) {
                Ok(r) => r,
                Err(_) => continue, // неизвестные события игнорируем
            };
            if resp.id != want_id {
                continue;
            }
            if !resp.ok {
                return Err(super::DaemonError::from_response(resp, "unknown error").into());
            }
            return Ok(resp);
        }
    }

    pub fn call(&mut self, req: &Request) -> Result<Response> {
        let id = self.send(req)?;
        self.recv(id)
    }

    pub fn list(&mut self) -> Result<Vec<SessionInfo>> {
        let resp = self.call(&Request::List)?;
        Ok(resp
            .data
            .map(|d| serde_json::from_value(d).unwrap_or_default())
            .unwrap_or_default())
    }

    pub fn create(&mut self, name: &str, profile: &str, workdir: &str) -> Result<SessionInfo> {
        let resp = self.call(&Request::Create {
            name: name.into(),
            profile: profile.into(),
            workdir: workdir.into(),
            env: Default::default(),
        })?;
        Ok(resp
            .data
            .map(|d| serde_json::from_value(d).unwrap_or_default())
            .unwrap_or_default())
    }

    pub fn ensure(
        &mut self,
        name: &str,
        profile: &str,
        workdir: &str,
        session_id: Option<String>,
    ) -> Result<SessionInfo> {
        let resp = self.call(&Request::Ensure {
            name: name.into(),
            profile: profile.into(),
            workdir: workdir.into(),
            session_id,
            env: Default::default(),
            fork_from: None,
        })?;
        Ok(resp
            .data
            .map(|d| serde_json::from_value(d).unwrap_or_default())
            .unwrap_or_default())
    }

    /// Новая сессия — форк разговора `from` (он может быть открыт где-то ещё).
    pub fn fork(
        &mut self,
        name: &str,
        profile: &str,
        workdir: &str,
        from: &str,
    ) -> Result<SessionInfo> {
        let resp = self.call(&Request::Ensure {
            name: name.into(),
            profile: profile.into(),
            workdir: workdir.into(),
            session_id: None,
            env: Default::default(),
            fork_from: Some(from.into()),
        })?;
        Ok(resp
            .data
            .map(|d| serde_json::from_value(d).unwrap_or_default())
            .unwrap_or_default())
    }

    pub fn delete(&mut self, name: &str) -> Result<()> {
        self.call(&Request::Delete { name: name.into() })?;
        Ok(())
    }

    pub fn input(&mut self, name: &str, data: &[u8]) -> Result<()> {
        self.call(&Request::Input {
            name: name.into(),
            data: data.to_vec(),
        })?;
        Ok(())
    }

    pub fn resize(&mut self, name: &str, cols: u16, rows: u16) -> Result<()> {
        self.call(&Request::Resize {
            name: name.into(),
            cols,
            rows,
        })?;
        Ok(())
    }

    pub fn call_stop(&mut self, name: &str) -> Result<()> {
        self.call(&Request::Stop { name: name.into() })?;
        Ok(())
    }

    pub fn artifacts(&mut self, name: &str) -> Result<serde_json::Value> {
        let resp = self.call(&Request::Artifacts { name: name.into() })?;
        Ok(resp.data.unwrap_or(serde_json::json!([])))
    }

    pub fn signal(&mut self, name: &str, sig: i32) -> Result<()> {
        self.call(&Request::Signal {
            name: name.into(),
            sig,
        })?;
        Ok(())
    }

    /// Attach: ack + хвост истории в очередь; затем reader-поток на сокет.
    /// Subscribes to the session list: the connection becomes a stream of full lists, the
    /// first one right away. Blocks in `next_update` until something changes.
    pub fn watch(mut self) -> Result<WatchStream> {
        self.call(&Request::Watch)?;
        Ok(WatchStream {
            stream: self.stream,
        })
    }

    pub fn attach(&mut self, name: &str) -> Result<AttachStream> {
        self.attach_at(name, 0)
    }

    /// Attach с cursor: daemon пришлёт вывод после after_off (или Gap+tail).
    pub fn attach_at(&mut self, name: &str, after_off: u64) -> Result<AttachStream> {
        self.next += 1;
        let id = self.next;
        let req = serde_json::to_value(Request::Attach {
            name: name.into(),
            after_off,
        })?;
        let mut v = req;
        v["id"] = serde_json::json!(id);
        write_frame(&mut self.stream, serde_json::to_vec(&v)?.as_slice(), false)?;

        let (tx, rx) = crossbeam_channel::unbounded::<AttachFrame>();
        loop {
            let (binary, payload) = read_frame(&mut self.stream)?;
            if binary {
                let _ = tx.send(AttachFrame::Output(payload));
                continue;
            }
            if let Some(ev) = parse_event(&payload) {
                let _ = tx.send(AttachFrame::Event(ev));
                continue;
            }
            let resp: Response = serde_json::from_slice(&payload)?;
            if !resp.ok {
                return Err(super::DaemonError::from_response(resp, "attach failed").into());
            }
            break;
        }

        let mut r = self.stream.try_clone()?;
        let tx2 = tx.clone();
        std::thread::Builder::new()
            .name("attach-reader".into())
            .spawn(move || loop {
                match read_frame(&mut r) {
                    Ok((binary, payload)) => {
                        let frame = if binary {
                            AttachFrame::Output(payload)
                        } else {
                            match parse_event(&payload) {
                                Some(ev) => AttachFrame::Event(ev),
                                None => continue,
                            }
                        };
                        if tx2.send(frame).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            })
            .ok();

        Ok(AttachStream {
            rx,
            stream: self.stream.try_clone()?,
            cursor: 0,
        })
    }
}

/// Событие attach-коннекта (JSON-фрейм с тегом `type`); None — не событие.
fn parse_event(payload: &[u8]) -> Option<AttachEvent> {
    match serde_json::from_slice::<super::AttachEvent>(payload).ok()? {
        super::AttachEvent::TailEnd { offset } => Some(AttachEvent::TailEnd { offset }),
        super::AttachEvent::Status { status, exit_code } => {
            Some(AttachEvent::Status { status, exit_code })
        }
        super::AttachEvent::Gap { dropped } => Some(AttachEvent::Gap { dropped }),
    }
}

pub enum AttachEvent {
    TailEnd {
        offset: u64,
    },
    Status {
        status: String,
        exit_code: i32,
    },
    /// Cursor протух — следом придёт полный хвост; экран надо сбросить.
    Gap {
        dropped: u64,
    },
}

pub enum AttachFrame {
    Output(Vec<u8>),
    Event(AttachEvent),
}

/// События attach: вывод пишется в `sink` (обычно stdout), события возвращаются.
pub struct AttachStream {
    rx: Receiver<AttachFrame>,
    stream: UnixStream,
    pub cursor: u64,
}

impl AttachStream {
    /// Неблокирующий опрос. Вывод → sink; события → Ok(Some).
    pub fn pump<W: Write>(&mut self, sink: &mut W) -> Result<Option<AttachEvent>> {
        loop {
            match self.rx.try_recv() {
                Ok(AttachFrame::Output(data)) => {
                    self.cursor += data.len() as u64;
                    sink.write_all(&data)?;
                    sink.flush().ok();
                }
                Ok(AttachFrame::Event(ev)) => return Ok(Some(self.track(ev))),
                Err(crossbeam_channel::TryRecvError::Empty) => return Ok(None),
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    bail!("connection closed")
                }
            }
        }
    }

    /// Неблокирующий опрос с выводом через колбэк (для UI-воркеров).
    pub fn pump_with(&mut self, mut on_output: impl FnMut(&[u8])) -> Result<Option<AttachEvent>> {
        loop {
            match self.rx.try_recv() {
                Ok(AttachFrame::Output(data)) => {
                    self.cursor += data.len() as u64;
                    on_output(&data)
                }
                Ok(AttachFrame::Event(ev)) => return Ok(Some(self.track(ev))),
                Err(crossbeam_channel::TryRecvError::Empty) => return Ok(None),
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    bail!("connection closed")
                }
            }
        }
    }

    /// Хвост считался до tail_end — после него курсор = позиция в логе демона.
    fn track(&mut self, ev: AttachEvent) -> AttachEvent {
        if let AttachEvent::TailEnd { offset } = ev {
            self.cursor = offset;
        }
        ev
    }

    /// Блокирует, пока не придёт кадр attach или сообщение в `other` (ничего не забирает).
    pub fn wait_ready<T>(&self, other: &Receiver<T>, timeout: std::time::Duration) {
        let mut sel = crossbeam_channel::Select::new();
        sel.recv(&self.rx);
        sel.recv(other);
        let _ = sel.ready_timeout(timeout);
    }

    pub fn send_input(&mut self, data: &[u8]) -> Result<()> {
        write_frame(&mut self.stream, data, true)?;
        Ok(())
    }

    pub fn send_resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let payload = serde_json::to_vec(&serde_json::json!({
            "type": "resize", "cols": cols, "rows": rows
        }))?;
        write_frame(&mut self.stream, &payload, false)?;
        Ok(())
    }
}

pub struct WatchStream {
    stream: UnixStream,
}

impl WatchStream {
    /// The next session list; an error means the daemon went away.
    pub fn next_update(&mut self) -> Result<Vec<SessionInfo>> {
        let update: super::SessionsUpdate = read_json(&mut self.stream)?;
        Ok(update.sessions)
    }
}
