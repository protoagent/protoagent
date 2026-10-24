//! Блокирующий клиент протокола (CLI и UI).

use super::{
    read_frame, read_json, write_frame, write_json, Hello, HelloAck, Request, Response,
    SessionInfo, PROTO_VERSION,
};
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

pub fn sock_path() -> PathBuf {
    if let Ok(v) = std::env::var("PROTOAGENT_HOME") {
        if !v.is_empty() {
            return PathBuf::from(v).join("daemon.sock");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".protoagent").join("daemon.sock")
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
                bail!("{}", resp.error.unwrap_or_else(|| "unknown error".into()));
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
    pub fn attach(&mut self, name: &str) -> Result<AttachStream> {
        self.attach_at(name, 0)
    }

    /// Attach с cursor: daemon пришлёт вывод после after_off (или Gap+tail).
    pub fn attach_at(&mut self, name: &str, after_off: u64) -> Result<AttachStream> {
        self.next += 1;
        let id = self.next;
        let req = serde_json::to_value(Request::Attach {
            name: name.into(),
            after_gen: 0,
            after_off,
        })?;
        let mut v = req;
        v["id"] = serde_json::json!(id);
        write_frame(&mut self.stream, serde_json::to_vec(&v)?.as_slice(), false)?;

        let (tx, rx) = std::sync::mpsc::channel::<AttachFrame>();
        loop {
            let (binary, payload) = read_frame(&mut self.stream)?;
            if binary {
                let _ = tx.send(AttachFrame::Output(payload));
                continue;
            }
            if let Ok(ev) = serde_json::from_slice::<AttachEventLike>(&payload) {
                match ev.kind.as_str() {
                    "tail_end" => {
                        let _ = tx.send(AttachFrame::Event(AttachEvent::TailEnd));
                        continue;
                    }
                    other => {
                        let _ = tx.send(AttachFrame::Event(AttachEvent::Status {
                            status: other.into(),
                            exit_code: ev.exit_code.unwrap_or(0),
                        }));
                        continue;
                    }
                }
            }
            let resp: Response = serde_json::from_slice(&payload)?;
            if !resp.ok {
                bail!("{}", resp.error.unwrap_or_else(|| "attach failed".into()));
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
                            match serde_json::from_slice::<AttachEventLike>(&payload) {
                                Ok(ev) => match ev.kind.as_str() {
                                    "tail_end" => AttachEvent::TailEnd,
                                    other => AttachEvent::Status {
                                        status: other.into(),
                                        exit_code: ev.exit_code.unwrap_or(0),
                                    },
                                },
                                Err(_) => continue,
                            }
                            .into_frame()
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

#[derive(serde::Deserialize)]
struct AttachEventLike {
    kind: String,
    #[serde(default)]
    exit_code: Option<i32>,
}

pub enum AttachEvent {
    TailEnd,
    Status { status: String, exit_code: i32 },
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
                Ok(AttachFrame::Event(ev)) => return Ok(Some(ev)),
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    bail!("connection closed")
                }
            }
        }
    }

    /// Неблокирующий опрос с выводом через колбэк (для UI-воркеров).
    pub fn pump_with(&mut self, mut on_output: impl FnMut(&[u8])) -> Result<Option<AttachEvent>> {
        loop {
            match self.rx.try_recv() {
                Ok(AttachFrame::Output(data)) => on_output(&data),
                Ok(AttachFrame::Event(ev)) => return Ok(Some(ev)),
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    bail!("connection closed")
                }
            }
        }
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

impl AttachEvent {
    fn into_frame(self) -> AttachFrame {
        AttachFrame::Event(self)
    }
}
