//! Blocking protocol client (CLI and UI).
//!
//! Blocking client for the daemon socket. Connect with [`connect_or_spawn`] (or
//! [`Connection::connect`]), then use the typed methods or [`Connection::call`].
//!
//! ```no_run
//! use protoagent_protocol::client;
//!
//! let mut conn = client::connect_or_spawn()?;
//! for s in conn.list()? {
//!     println!("{} {}", s.name, s.status.as_str());
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

use super::{
    read_frame, read_frame_into, read_json, write_frame, write_json, Hello, HelloAck, Request,
    Response, SessionInfo, PROTO_VERSION,
};
use anyhow::{bail, Context, Result};
use crossbeam_channel::Receiver;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::VecDeque;
use std::io::{BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

const REUSABLE_BUF_CAP: usize = 64 * 1024;
static DEFAULT_CLIENT: OnceLock<&'static str> = OnceLock::new();

/// Sets the process-wide default client prefix sent in [`Hello::client`] (e.g. `"ui"`).
pub fn set_default_client(name: &'static str) {
    let _ = DEFAULT_CLIENT.set(name);
}

fn default_client_string() -> String {
    format!(
        "{}/{}",
        DEFAULT_CLIENT.get().copied().unwrap_or("cli"),
        crate::VERSION
    )
}

#[derive(Serialize)]
struct WireReq<'a> {
    id: u64,
    #[serde(flatten)]
    action: &'a Request,
}

#[derive(Deserialize)]
struct RawResponse {
    #[serde(default)]
    id: u64,
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    data: Option<Box<RawValue>>,
}

fn shrink_buf(buf: &mut Vec<u8>) {
    buf.clear();
    if buf.capacity() > REUSABLE_BUF_CAP {
        buf.shrink_to(0);
    }
}

/// Protoagent home directory: `PROTOAGENT_HOME` or `~/.protoagent`.
/// The one resolver of the home (`core::paths::home` delegates here). Binaries call it once at
/// startup and pass the result down; tests pass their own temp dir instead of setting the env.
pub fn home() -> PathBuf {
    if let Ok(v) = std::env::var("PROTOAGENT_HOME") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home).join(".protoagent")
}

/// The daemon socket of `home`.
pub fn sock_in(home: &Path) -> PathBuf {
    home.join("daemon.sock")
}

/// The daemon socket of the env's [`home`]: what [`Connection::connect`] and
/// [`connect_or_spawn`] use.
pub fn sock_path() -> PathBuf {
    sock_in(&home())
}

/// Per-session control socket passed to step sessions via `PROTOAGENT_CTL`.
pub fn ctl_sock_path() -> Option<PathBuf> {
    std::env::var_os("PROTOAGENT_CTL")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn daemon_pid_file() -> PathBuf {
    home().join("daemon.pid")
}

/// Identity of a binary file: replacing it (install, rebuild) changes it.
fn exe_id(path: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some(format!(
        "{}:{}:{}.{}",
        m.dev(),
        m.ino(),
        m.mtime(),
        m.mtime_nsec()
    ))
}

/// Daemon side: `daemon.pid` = pid, then the identity and path of its own binary, so clients
/// can tell it runs old code without `/proc/<pid>/exe`.
pub fn write_daemon_pid(pid: i32) -> std::io::Result<()> {
    let exe = std::env::current_exe().ok();
    let id = exe.as_deref().and_then(exe_id);
    let line = match (id, exe) {
        (Some(id), Some(exe)) => format!("{id} {}", exe.display()),
        // unknown identity: never report stale, or clients would restart it in a loop
        _ => "-".into(),
    };
    std::fs::write(daemon_pid_file(), format!("{pid}\n{line}\n"))
}

/// PID of the live daemon from `daemon.pid`.
pub fn daemon_pid() -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(daemon_pid_file())
        .ok()?
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()?;
    // zombie (exited, not yet reaped by parent) — no longer a live daemon
    protoagent_sys::proc_info(pid)
        .filter(|p| !p.zombie)
        .map(|p| p.pid)
}

/// Returns true if the daemon runs older code (its binary was replaced by a rebuild or install).
pub fn daemon_stale() -> bool {
    let sibling = sibling_bin("protoagentd").ok();
    daemon_pid().is_some()
        && std::fs::read_to_string(daemon_pid_file())
            .is_ok_and(|s| stale_record(&s, sibling.as_deref()))
}

/// `daemon.pid` contents → the recorded binary has been replaced since the daemon started,
/// or differs from the sibling `protoagentd` next to this client (e.g. versioned Cellar dir).
fn stale_record(s: &str, sibling: Option<&std::path::Path>) -> bool {
    match s.lines().nth(1).map(str::trim) {
        // pid only: written by a build older than this check
        None | Some("") => true,
        Some("-") => false,
        Some(line) => {
            let Some((id, path)) = line.split_once(' ') else {
                return false;
            };
            if exe_id(std::path::Path::new(path)).as_deref() != Some(id) {
                return true;
            }
            sibling.and_then(exe_id).is_some_and(|sib_id| sib_id != id)
        }
    }
}

/// A binary installed next to the running one (protoagent, protoagentd, protoagent-ui sit
/// together). Resolves symlinks first: macOS reports a symlink's own path as the current exe
/// (`~/.local/bin/protoagent` → the `.app`), Linux the target.
pub fn sibling_bin(name: &str) -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    Ok(exe.with_file_name(name))
}

/// Spawns `protoagentd` located next to the current binary (cli/ui).
/// Uses its own process group so closing the terminal or window does not kill the daemon.
pub fn spawn_daemon() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let daemon_bin = sibling_bin("protoagentd")?;
    let home = home();
    std::fs::create_dir_all(&home)?;
    let err = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("daemon.err"))?;
    let mut cmd = std::process::Command::new(&daemon_bin);
    for k in super::foreign_session_vars() {
        cmd.env_remove(k); // a daemon spawned from an agent must not inherit its session markers
    }
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(err)
        .process_group(0)
        .spawn()
        .with_context(|| format!("spawn {}", daemon_bin.display()))?;
    // we are the parent: reap the exit status so it does not linger as a zombie
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Connects to the daemon, spawning it and waiting up to 4s if not running.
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

/// Restarts the daemon: SIGTERM → it persists running sessions and stops agents →
/// the new daemon resumes them (same session id, output history in log).
pub fn restart_daemon() -> Result<Connection> {
    if let Some(pid) = daemon_pid() {
        let _ = protoagent_sys::send_sigterm(pid);
        // older versions stop sessions sequentially, up to 8s each
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while daemon_pid() == Some(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if daemon_pid() == Some(pid) {
            bail!("daemon {pid} did not stop in 60s");
        }
    }
    // older daemons do not remove the socket on exit, which would make available() falsely return true
    let _ = std::fs::remove_file(sock_path());
    connect_or_spawn()
}

/// A control connection to the daemon after the [`Hello`] handshake. Requests are sent one
/// at a time; [`watch`](Self::watch) and [`attach`](Self::attach) turn it into a stream.
pub struct Connection {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    send_buf: Vec<u8>,
    recv_buf: Vec<u8>,
    next: u64,
    /// [`HelloAck::caps`] of the daemon.
    caps: Option<Vec<String>>,
}

impl Connection {
    /// Something accepts connections on [`sock_path`].
    pub fn available() -> bool {
        Self::available_at(&sock_path())
    }

    /// Something accepts connections on `sock`.
    pub fn available_at(sock: &std::path::Path) -> bool {
        UnixStream::connect(sock).is_ok()
    }

    /// Connects to a running daemon and does the handshake; fails on a [`PROTO_VERSION`]
    /// mismatch. Routes through `PROTOAGENT_CTL` when set (step session socket).
    /// Does not start the daemon (see [`connect_or_spawn`]).
    pub fn connect() -> Result<Self> {
        if let Some(ctl) = ctl_sock_path() {
            return Self::connect_to(&ctl);
        }
        Self::connect_to(&sock_path())
    }

    /// [`connect`](Self::connect) to the daemon socket at `sock`: the local one, or the local
    /// end of an SSH tunnel to a node's daemon. The wire is the same.
    pub fn connect_to(sock: &std::path::Path) -> Result<Self> {
        Self::handshake(sock, None, &default_client_string())
    }

    /// [`connect_to`](Self::connect_to) with an explicit [`Hello::client`] identity string.
    pub fn connect_to_as(sock: &std::path::Path, client: &str) -> Result<Self> {
        Self::handshake(sock, None, client)
    }

    /// [`connect_to`](Self::connect_to), giving up if the handshake takes longer than
    /// `timeout`. For an SSH tunnel: its local end accepts even when ssh or the node's daemon
    /// is stuck, and the bare handshake would wait forever. The connection itself has no
    /// timeout after that (an attach may stay quiet for hours).
    pub fn connect_to_within(sock: &std::path::Path, timeout: Duration) -> Result<Self> {
        Self::handshake(sock, Some(timeout), &default_client_string())
    }

    /// [`connect_to_within`](Self::connect_to_within) with an explicit [`Hello::client`] string.
    pub fn connect_to_within_as(
        sock: &std::path::Path,
        timeout: Duration,
        client: &str,
    ) -> Result<Self> {
        Self::handshake(sock, Some(timeout), client)
    }

    fn handshake(sock: &std::path::Path, timeout: Option<Duration>, client: &str) -> Result<Self> {
        let stream = UnixStream::connect(sock).context("daemon connect")?;
        let reader_stream = stream.try_clone().context("clone daemon stream")?;
        if timeout.is_some() {
            stream.set_read_timeout(timeout)?;
            stream.set_write_timeout(timeout)?;
        }
        let mut conn = Connection {
            stream,
            reader: BufReader::new(reader_stream),
            send_buf: Vec::new(),
            recv_buf: Vec::new(),
            next: 0,
            caps: None,
        };
        let hello = Hello {
            proto: PROTO_VERSION,
            client: client.to_string(),
            auth: None,
        };
        write_json(&mut conn.stream, &hello)?;
        let ack: HelloAck = read_json(&mut conn.reader).context("daemon handshake")?;
        if ack.proto != PROTO_VERSION {
            bail!("daemon proto {} != our {}", ack.proto, PROTO_VERSION);
        }
        conn.caps = ack.caps;
        if timeout.is_some() {
            // Best-effort clear: on macOS, SO_RCVTIMEO/SO_SNDTIMEO returns EINVAL if the peer
            // closed the socket right after sending HelloAck.
            let _ = conn.stream.set_read_timeout(None);
            let _ = conn.stream.set_write_timeout(None);
        }
        Ok(conn)
    }

    /// Sets read and write timeouts on the underlying socket (`None` clears them).
    pub fn set_io_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.stream.set_read_timeout(timeout)?;
        self.stream.set_write_timeout(timeout)?;
        Ok(())
    }

    /// Whether the daemon knows capability `cap` (a [`crate::cap`] name): `None` for a daemon
    /// that reports no capabilities (older than [`HelloAck::caps`]), whose support is unknown.
    pub fn supports(&self, cap: &str) -> Option<bool> {
        self.caps.as_ref().map(|c| c.iter().any(|x| x == cap))
    }

    /// The daemon reported its capabilities and `cap` is not among them: skip the request and
    /// take the fallback directly. False for a daemon without the list (try, then fall back).
    pub fn lacks(&self, cap: &str) -> bool {
        self.supports(cap) == Some(false)
    }

    fn send(&mut self, req: &Request) -> Result<u64> {
        self.next += 1;
        let id = self.next;
        self.send_buf.clear();
        serde_json::to_writer(&mut self.send_buf, &WireReq { id, action: req })?;
        let res = write_frame(&mut self.stream, &self.send_buf, false);
        shrink_buf(&mut self.send_buf);
        res?;
        Ok(id)
    }

    fn recv_raw(&mut self, want_id: u64) -> Result<RawResponse> {
        loop {
            read_frame_into(&mut self.reader, &mut self.recv_buf)?;
            let parsed = serde_json::from_slice::<RawResponse>(&self.recv_buf);
            shrink_buf(&mut self.recv_buf);
            let resp = match parsed {
                Ok(r) => r,
                Err(_) => continue, // ignore unknown events
            };
            // id 0: the daemon could not parse the request (an action an old daemon does not
            // know); requests on a connection are sequential, so it answers this one
            if resp.id != want_id && !(resp.id == 0 && !resp.ok) {
                continue;
            }
            if !resp.ok {
                let err_resp = Response {
                    id: resp.id,
                    ok: false,
                    error: resp.error,
                    code: resp.code,
                    data: None,
                };
                return Err(super::DaemonError::from_response(err_resp, "unknown error").into());
            }
            return Ok(resp);
        }
    }

    /// Sends `req` with a fresh `id` and waits for its [`Response`]; frames with other ids
    /// are skipped. `ok: false` becomes a [`DaemonError`](crate::DaemonError).
    ///
    /// ```no_run
    /// use protoagent_protocol::{client::Connection, Request};
    ///
    /// let mut conn = Connection::connect()?;
    /// let health = conn.call(&Request::Health)?.data;
    /// # let _ = health;
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn call(&mut self, req: &Request) -> Result<Response> {
        let id = self.send(req)?;
        let raw = self.recv_raw(id)?;
        let data = match raw.data {
            Some(d) => Some(serde_json::from_str(d.get()).context("decode daemon reply")?),
            None => None,
        };
        Ok(Response {
            id: raw.id,
            ok: raw.ok,
            error: raw.error,
            code: raw.code,
            data,
        })
    }

    /// Sends `req` and decodes the response `data` directly into `T` without an intermediate
    /// `serde_json::Value` DOM. Fails if `data` is absent.
    pub fn call_as<T: serde::de::DeserializeOwned>(&mut self, req: &Request) -> Result<T> {
        let id = self.send(req)?;
        let raw = self.recv_raw(id)?;
        let d = raw.data.context("daemon reply has no data")?;
        serde_json::from_str(d.get()).context("decode daemon reply")
    }

    /// Sends `req` and decodes the response `data` directly into `T` (treating absent `data` as
    /// JSON `null`) without an intermediate `serde_json::Value` DOM.
    pub fn call_as_or_null<T: serde::de::DeserializeOwned>(&mut self, req: &Request) -> Result<T> {
        let id = self.send(req)?;
        let raw = self.recv_raw(id)?;
        let json = raw.data.as_deref().map_or("null", RawValue::get);
        serde_json::from_str(json).context("decode daemon reply")
    }

    /// Sends `req` and checks `ok: true` without parsing `data`.
    fn call_ok(&mut self, req: &Request) -> Result<()> {
        let id = self.send(req)?;
        let _ = self.recv_raw(id)?;
        Ok(())
    }

    /// All sessions with their live metrics.
    pub fn list(&mut self) -> Result<Vec<SessionInfo>> {
        self.call_as(&Request::List)
    }

    /// Creates and starts a session from `profile`.
    pub fn create(&mut self, name: &str, profile: &str, workdir: &str) -> Result<SessionInfo> {
        self.call_as(&Request::Create {
            name: name.into(),
            profile: profile.into(),
            workdir: workdir.into(),
            env: Default::default(),
        })
    }

    /// Returns the session `name`, creating it if missing; `session_id` resumes that agent
    /// conversation.
    pub fn ensure(
        &mut self,
        name: &str,
        profile: &str,
        workdir: &str,
        session_id: Option<String>,
    ) -> Result<SessionInfo> {
        self.call_as(&Request::Ensure {
            name: name.into(),
            profile: profile.into(),
            workdir: workdir.into(),
            session_id,
            env: Default::default(),
            fork_from: None,
        })
    }

    /// Creates a new session by forking conversation `from` (which may be open elsewhere).
    pub fn fork(
        &mut self,
        name: &str,
        profile: &str,
        workdir: &str,
        from: &str,
    ) -> Result<SessionInfo> {
        self.call_as(&Request::Ensure {
            name: name.into(),
            profile: profile.into(),
            workdir: workdir.into(),
            session_id: None,
            env: Default::default(),
            fork_from: Some(from.into()),
        })
    }

    /// Deletes the session and its logs.
    pub fn delete(&mut self, name: &str) -> Result<()> {
        self.call_ok(&Request::Delete { name: name.into() })
    }

    /// Writes `data` to the session's PTY without attaching.
    pub fn input(&mut self, name: &str, data: &[u8]) -> Result<()> {
        self.call_ok(&Request::Input {
            name: name.into(),
            data: data.to_vec(),
        })
    }

    /// Answers a headless agent's pending permission question using the semantic
    /// [`super::PermissionDecision`] request, falling back to legacy `Request::AnswerPermission`
    /// for older daemons without [`super::cap::SEMANTIC_CONTROL`].
    pub fn session_permission(
        &mut self,
        name: &str,
        request_id: &str,
        decision: super::PermissionDecision,
    ) -> Result<()> {
        if self.lacks(super::cap::SEMANTIC_CONTROL) {
            let legacy = legacy_claude_permission(&decision)?;
            return self.answer_permission(name, request_id, legacy);
        }
        let req = Request::SessionPermission {
            name: name.into(),
            request_id: request_id.into(),
            decision: decision.clone(),
        };
        match self.call_ok(&req) {
            Ok(()) => Ok(()),
            Err(e) if super::is_unknown_request(&e) => {
                let legacy = legacy_claude_permission(&decision)?;
                self.answer_permission(name, request_id, legacy)
            }
            Err(e) => Err(e),
        }
    }

    /// Sends a semantic [`super::SessionControl`] command to a headless agent, falling back to
    /// legacy `Request::Control` for older daemons without [`super::cap::SEMANTIC_CONTROL`].
    pub fn session_control(
        &mut self,
        name: &str,
        control: super::SessionControl,
    ) -> Result<serde_json::Value> {
        if self.lacks(super::cap::SEMANTIC_CONTROL) {
            let legacy = legacy_claude_control(&control)?;
            return self.control(name, legacy);
        }
        let req = Request::SessionControl {
            name: name.into(),
            control: control.clone(),
        };
        match self.call(&req) {
            Ok(resp) => Ok(resp.data.unwrap_or_default()),
            Err(e) if super::is_unknown_request(&e) => {
                let legacy = legacy_claude_control(&control)?;
                self.control(name, legacy)
            }
            Err(e) => Err(e),
        }
    }

    /// Sends a structured prompt (with optional blob-referenced images) to an ACP/RPC session.
    ///
    /// Falls back to `legacy_fallback` (or raw `text`) via [`Self::input`] on older daemons that
    /// lack `cap::ACP`, return `is_unknown_request`, or return `ERR_UNSUPPORTED` when no image
    /// blobs are attached; otherwise returns an unsupported error.
    pub fn session_prompt_or_fallback(
        &mut self,
        name: &str,
        text: &str,
        images: Vec<super::BlobRef>,
        legacy_fallback: Option<&str>,
    ) -> Result<()> {
        let is_unsupported = |e: &anyhow::Error| {
            e.downcast_ref::<super::DaemonError>()
                .and_then(|d| d.code.as_deref())
                == Some(super::ERR_UNSUPPORTED)
        };
        if self.lacks(super::cap::ACP) {
            if images.is_empty() {
                return self.input(name, legacy_fallback.unwrap_or(text).as_bytes());
            }
            return Err(anyhow::Error::new(super::DaemonError {
                code: Some(super::ERR_UNSUPPORTED.into()),
                message: "daemon does not advertise acp capability for image prompts".into(),
            }));
        }
        let req = Request::SessionPrompt {
            name: name.into(),
            text: text.into(),
            images: images.clone(),
        };
        match self.call_ok(&req) {
            Ok(()) => Ok(()),
            Err(e)
                if (super::is_unknown_request(&e) || is_unsupported(&e)) && images.is_empty() =>
            {
                self.input(name, legacy_fallback.unwrap_or(text).as_bytes())
            }
            Err(e) if super::is_unknown_request(&e) => {
                Err(anyhow::Error::new(super::DaemonError {
                    code: Some(super::ERR_UNSUPPORTED.into()),
                    message: "daemon does not support session_prompt with image blobs".into(),
                }))
            }
            Err(e) => Err(e),
        }
    }

    /// Sends a structured prompt (with optional blob-referenced images) to an ACP/RPC session.
    ///
    /// Falls back to raw [`Self::input`] on older daemons that do not know `session_prompt` when
    /// no image blobs are attached; otherwise returns an unsupported error.
    pub fn session_prompt(
        &mut self,
        name: &str,
        text: &str,
        images: Vec<super::BlobRef>,
    ) -> Result<()> {
        self.session_prompt_or_fallback(name, text, images, None)
    }

    /// Uploads a base64-encoded blob (`<= 2 MiB` decoded) to a session's blob store.
    pub fn blob_put(
        &mut self,
        session: &str,
        mime: &str,
        data_b64: &str,
    ) -> Result<super::BlobRef> {
        let req = Request::BlobPut {
            session: session.into(),
            mime: mime.into(),
            data_b64: data_b64.into(),
        };
        match self.call(&req) {
            Ok(resp) => {
                let data = resp.data.unwrap_or_default();
                serde_json::from_value(data).context("parse BlobRef response")
            }
            Err(e) if super::is_unknown_request(&e) => {
                Err(anyhow::Error::new(super::DaemonError {
                    code: Some(super::ERR_UNSUPPORTED.into()),
                    message: "daemon does not support blob_put".into(),
                }))
            }
            Err(e) => Err(e),
        }
    }

    /// Fetches a byte slice (`limit <= 1 MiB`) from a session's blob store.
    pub fn blob_get(
        &mut self,
        session: &str,
        sha256: &str,
        offset: u64,
        limit: u32,
    ) -> Result<serde_json::Value> {
        let req = Request::BlobGet {
            session: session.into(),
            sha256: sha256.into(),
            offset,
            limit,
        };
        match self.call(&req) {
            Ok(resp) => Ok(resp.data.unwrap_or_default()),
            Err(e) if super::is_unknown_request(&e) => {
                Err(anyhow::Error::new(super::DaemonError {
                    code: Some(super::ERR_UNSUPPORTED.into()),
                    message: "daemon does not support blob_get".into(),
                }))
            }
            Err(e) => Err(e),
        }
    }

    /// Flushes live session wire rings to `{name}.wire.jsonl` (all sessions when `name` is `None`).
    /// Returns `Ok(false)` when an older daemon does not recognize `flush_wire_ring`.
    pub fn flush_wire_ring(&mut self, name: Option<&str>) -> Result<bool> {
        let req = Request::FlushWireRing {
            name: name.map(str::to_string),
        };
        match self.call(&req) {
            Ok(_) => Ok(true),
            Err(e) if super::is_unknown_request(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Answers a headless agent's `can_use_tool` question (see `Request::AnswerPermission`).
    pub fn answer_permission(
        &mut self,
        name: &str,
        request_id: &str,
        response: serde_json::Value,
    ) -> Result<()> {
        self.call_ok(&Request::AnswerPermission {
            name: name.into(),
            request_id: request_id.into(),
            response,
        })
    }

    /// Sends a control request to a headless agent and returns the CLI's `response` (see
    /// `Request::Control`).
    pub fn control(&mut self, name: &str, request: serde_json::Value) -> Result<serde_json::Value> {
        let resp = self.call(&Request::Control {
            name: name.into(),
            request,
        })?;
        Ok(resp.data.unwrap_or_default())
    }

    /// Stops a headless agent's current turn; the CLI cancels its pending questions itself.
    pub fn interrupt(&mut self, name: &str) -> Result<()> {
        self.session_control(name, super::SessionControl::Interrupt)?;
        Ok(())
    }

    /// Resizes the session's PTY.
    pub fn resize(&mut self, name: &str, cols: u16, rows: u16) -> Result<()> {
        self.call_ok(&Request::Resize {
            name: name.into(),
            cols,
            rows,
        })
    }

    /// Halts all work (`on`) or lets sessions start again.
    pub fn call_halt(&mut self, on: bool) -> Result<()> {
        self.call_ok(&Request::Halt { on })
    }

    /// Sets or clears the session's colour tag.
    pub fn set_color(&mut self, name: &str, color: Option<u8>) -> Result<()> {
        self.call_ok(&Request::SetColor {
            name: name.into(),
            color,
        })
    }

    /// Stops the session (it stays in the list).
    pub fn call_stop(&mut self, name: &str) -> Result<()> {
        self.call_ok(&Request::Stop { name: name.into() })
    }

    /// Copies the daemon machine's file `path` into `out` chunk by chunk ([`super::READ_CHUNK`]
    /// each), so a file of any size never makes one big reply; the bytes written.
    pub fn read_file(&mut self, path: &str, out: &mut impl Write) -> Result<u64> {
        let mut offset = 0;
        loop {
            let chunk: super::FileChunk = self.call_as(&Request::ReadFile {
                path: path.into(),
                offset,
                len: super::READ_CHUNK,
            })?;
            let bytes = chunk.bytes()?;
            out.write_all(&bytes)?;
            offset += bytes.len() as u64;
            if bytes.is_empty() || offset >= chunk.size {
                return Ok(offset);
            }
        }
    }

    /// Atomically writes `bytes` (at most [`super::MAX_WRITE_FILE`]) to `path` on the daemon
    /// machine, failing with [`super::ERR_CONFLICT`] if `expected_mtime_ms` does not match disk.
    pub fn write_file(
        &mut self,
        path: &str,
        bytes: &[u8],
        expected_mtime_ms: Option<i64>,
    ) -> Result<super::FileEntry> {
        use base64::Engine;
        anyhow::ensure!(
            bytes.len() <= super::MAX_WRITE_FILE,
            "file exceeds {} byte write limit",
            super::MAX_WRITE_FILE
        );
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        self.call_as(&Request::WriteFile {
            path: path.into(),
            data,
            expected_mtime_ms,
        })
    }

    /// Lists entries in the daemon machine's absolute directory `path`, paginated from `offset`
    /// with at most `limit` entries (0 uses [`super::LIST_FILES_LIMIT`]).
    pub fn list_files(
        &mut self,
        path: &str,
        offset: u32,
        limit: u32,
    ) -> Result<super::FileListing> {
        self.call_as(&Request::ListFiles {
            path: path.into(),
            offset,
            limit,
        })
    }

    /// Reads metadata for a single path on the daemon machine.
    pub fn stat_file(&mut self, path: &str) -> Result<super::FileEntry> {
        self.call_as(&Request::StatFile { path: path.into() })
    }

    /// Creates a directory at `path` on the daemon machine.
    pub fn create_dir(&mut self, path: &str) -> Result<()> {
        self.call_ok(&Request::CreateDir { path: path.into() })
    }

    /// Renames `from` to `to` on the daemon machine.
    pub fn rename_path(&mut self, from: &str, to: &str) -> Result<()> {
        self.call_ok(&Request::RenamePath {
            from: from.into(),
            to: to.into(),
        })
    }

    /// Deletes `path` on the daemon machine.
    pub fn delete_path(&mut self, path: &str, recursive: bool) -> Result<()> {
        self.call_ok(&Request::DeletePath {
            path: path.into(),
            recursive,
        })
    }

    /// Whether the connected daemon reports [`super::cap::WRITE_FILE`] (or predates `caps`, in
    /// which case saving falls back to trying `WriteFile` and checking `is_unknown_request`).
    pub fn supports_write_file(&self) -> bool {
        !self.lacks(super::cap::WRITE_FILE)
    }

    /// Queries the daemon node's installed per-agent model and custom-agent catalogs.
    ///
    /// Returns `Ok(None)` when the daemon predates [`super::cap::AGENT_CATALOG`] (or rejects the
    /// request with `is_unknown_request`), letting callers decide whether to fall back to local
    /// discovery (for the local node only).
    pub fn agent_catalog(
        &mut self,
        workdir: Option<&str>,
        refresh: bool,
    ) -> Result<Option<Vec<super::AgentCatalog>>> {
        if self.lacks(super::cap::AGENT_CATALOG) {
            return Ok(None);
        }
        match self.call_as(&Request::AgentCatalog {
            workdir: workdir.map(str::to_string),
            refresh,
        }) {
            Ok(cats) => Ok(Some(cats)),
            Err(e) if super::is_unknown_request(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Recursively lists project file paths under absolute directory `root`.
    /// Older daemons that do not know `find_files` return an empty result.
    pub fn find_files(&mut self, root: &str, limit: u32) -> Result<super::FindFilesResult> {
        match self.call_as(&Request::FindFiles {
            root: root.into(),
            limit,
        }) {
            Ok(res) => Ok(res),
            Err(e) if super::is_unknown_request(&e) => Ok(super::FindFilesResult {
                root: root.into(),
                files: Vec::new(),
                truncated: false,
            }),
            Err(e) => Err(e),
        }
    }

    /// Searches UTF-8 text files under absolute directory `root` (or inside a single file) for
    /// `query`. Older daemons that do not know `search_files` return an empty result.
    pub fn search_files(
        &mut self,
        root: &str,
        query: &str,
        case_sensitive: bool,
        limit: u32,
    ) -> Result<super::SearchFilesResult> {
        self.search_files_opts(root, query, case_sensitive, false, "", limit)
    }

    /// Searches UTF-8 text files under `root` with optional regex and glob include filters.
    pub fn search_files_opts(
        &mut self,
        root: &str,
        query: &str,
        case_sensitive: bool,
        regex: bool,
        include_glob: &str,
        limit: u32,
    ) -> Result<super::SearchFilesResult> {
        match self.call_as(&Request::SearchFiles {
            root: root.into(),
            query: query.into(),
            case_sensitive,
            regex,
            include_glob: include_glob.into(),
            limit,
        }) {
            Ok(res) => Ok(res),
            Err(e) if super::is_unknown_request(&e) => Ok(super::SearchFilesResult::default()),
            Err(e) => Err(e),
        }
    }

    /// Atomically replaces all occurrences of `query` with `replacement` across files under `root`.
    #[allow(clippy::too_many_arguments)]
    pub fn replace_in_files(
        &mut self,
        root: &str,
        query: &str,
        replacement: &str,
        case_sensitive: bool,
        regex: bool,
        include_glob: &str,
        paths: Vec<String>,
    ) -> Result<super::ReplaceFilesResult> {
        self.call_as(&Request::ReplaceInFiles {
            root: root.into(),
            query: query.into(),
            replacement: replacement.into(),
            case_sensitive,
            regex,
            include_glob: include_glob.into(),
            paths,
        })
    }

    /// Computes per-line git working-tree changes against `HEAD` for absolute file `path`.
    /// Older daemons that do not know `git_file_diff` return an untracked empty result.
    pub fn git_file_diff(&mut self, path: &str) -> Result<super::GitFileDiffResult> {
        match self.call_as(&Request::GitFileDiff { path: path.into() }) {
            Ok(res) => Ok(res),
            Err(e) if super::is_unknown_request(&e) => Ok(super::GitFileDiffResult::default()),
            Err(e) => Err(e),
        }
    }

    /// Returns working-tree git status entries for the repository containing `root`.
    /// Older daemons that do not know `git_repo_status` return an empty map.
    pub fn git_repo_status(&mut self, root: &str) -> Result<super::GitRepoStatusResult> {
        match self.call_as(&Request::GitRepoStatus { root: root.into() }) {
            Ok(res) => Ok(res),
            Err(e) if super::is_unknown_request(&e) => Ok(super::GitRepoStatusResult::default()),
            Err(e) => Err(e),
        }
    }

    /// Reverts a tracked file at absolute `path` back to `HEAD`.
    pub fn git_revert_file(&mut self, path: &str) -> Result<()> {
        self.call_ok(&Request::GitRevertFile { path: path.into() })
    }

    /// The session's artifacts as raw JSON (`[]` if none).
    pub fn artifacts(&mut self, name: &str) -> Result<serde_json::Value> {
        let resp = self.call(&Request::Artifacts { name: name.into() })?;
        Ok(resp.data.unwrap_or(serde_json::json!([])))
    }

    /// The last `lines` rows of the session's screen as styled segments. An old daemon
    /// answers with an error.
    pub fn screen(&mut self, name: &str, lines: u16) -> Result<Vec<crate::ScreenLine>> {
        let rows: Option<Vec<crate::ScreenLine>> = self.call_as_or_null(&Request::Screen {
            name: name.into(),
            lines,
        })?;
        Ok(rows.unwrap_or_default())
    }

    /// The assignment's Activity (turns and usage) as JSON (`core` types it); null while it has no
    /// transcript. An old daemon answers with an error (`is_unknown_request`).
    pub fn activity(&mut self, workdir: &str, key: &str) -> Result<serde_json::Value> {
        let resp = self.call(&Request::Activity {
            workdir: workdir.into(),
            key: key.into(),
        })?;
        Ok(resp.data.unwrap_or_default())
    }

    /// The project's pipelines with parse errors, as JSON (`core` types them).
    pub fn pipelines(&mut self, workdir: &str) -> Result<serde_json::Value> {
        let resp = self.call(&Request::Pipelines {
            workdir: workdir.into(),
        })?;
        Ok(resp.data.unwrap_or_default())
    }

    /// Starts a run; the answer is the run as JSON.
    pub fn run_start(
        &mut self,
        workdir: &str,
        pipeline: &str,
        task: &str,
        trust: bool,
        headless: bool,
    ) -> Result<serde_json::Value> {
        self.run_start_with_ticket(workdir, pipeline, task, trust, headless, "")
    }

    /// Starts a run linked to an optional `ticket` URL or identifier.
    pub fn run_start_with_ticket(
        &mut self,
        workdir: &str,
        pipeline: &str,
        task: &str,
        trust: bool,
        headless: bool,
        ticket: &str,
    ) -> Result<serde_json::Value> {
        let resp = self.call(&Request::RunStart {
            workdir: workdir.into(),
            pipeline: pipeline.into(),
            task: task.into(),
            trust,
            headless,
            ticket: ticket.into(),
        })?;
        Ok(resp.data.unwrap_or_default())
    }

    /// The project's runs as JSON.
    pub fn runs(&mut self, workdir: &str) -> Result<serde_json::Value> {
        let resp = self.call(&Request::Runs {
            workdir: workdir.into(),
        })?;
        Ok(resp.data.unwrap_or_default())
    }

    /// A user's decision on a run; `reason` matters for `reject`.
    pub fn run_action(
        &mut self,
        workdir: &str,
        run: &str,
        verb: crate::RunVerb,
        reason: &str,
    ) -> Result<()> {
        self.call_ok(&Request::RunAction {
            workdir: workdir.into(),
            run: run.into(),
            verb,
            reason: reason.into(),
        })
    }

    /// Runs a paused or finished run again from step index `step`; see `Request::RunReplay`.
    /// A daemon without [`crate::cap::RUN_REPLAY`] gets no fallback request, only a clear error.
    pub fn run_replay(
        &mut self,
        workdir: &str,
        run: &str,
        step: usize,
        feedback: &str,
    ) -> Result<()> {
        const OLD: &str =
            "this daemon cannot replay runs; update it with `protoagent daemon --restart`";
        if self.lacks(crate::cap::RUN_REPLAY) {
            bail!(OLD);
        }
        let r = self.call_ok(&Request::RunReplay {
            workdir: workdir.into(),
            run: run.into(),
            step,
            feedback: feedback.into(),
        });
        match r {
            Err(e) if super::is_unknown_request(&e) => bail!(OLD),
            r => r,
        }
    }

    /// Starts a pipeline step on this node; see `Request::StepStart`. A daemon without
    /// [`crate::cap::STEP_START`] gets no fallback request, only a clear error.
    pub fn step_start(&mut self, package: crate::StepPackage) -> Result<()> {
        let r = self.step_support();
        r.and_then(|()| self.call_ok(&Request::StepStart { package }))
            .map_err(step_error)
    }

    /// Fails when this daemon says it cannot run steps of other nodes; ask before packing one.
    pub fn step_support(&self) -> Result<()> {
        if self.lacks(crate::cap::STEP_START) {
            bail!(NO_STEPS);
        }
        Ok(())
    }

    /// How far a step started with [`step_start`](Self::step_start) is; see `Request::StepPoll`.
    pub fn step_poll(&mut self, token: &str) -> Result<crate::StepReport> {
        self.call_as(&Request::StepPoll {
            token: token.into(),
        })
        .map_err(step_error)
    }

    /// Ends a step started with [`step_start`](Self::step_start); see `Request::StepDrop`.
    pub fn step_drop(&mut self, token: &str, discard: bool) -> Result<()> {
        self.call_ok(&Request::StepDrop {
            token: token.into(),
            discard,
        })
        .map_err(step_error)
    }

    /// Drops a project from the node's recents; see `Request::ProjectForget`.
    pub fn project_forget(&mut self, workdir: &str) -> Result<()> {
        self.call_ok(&Request::ProjectForget {
            workdir: workdir.into(),
        })
    }

    /// Creates and initializes a project on the node; returns the created path.
    pub fn project_create(
        &mut self,
        parent: &str,
        name: &str,
        desc: &str,
        init_git: bool,
    ) -> Result<String> {
        self.call_as(&Request::ProjectCreate {
            parent: parent.into(),
            name: name.into(),
            desc: desc.into(),
            init_git,
        })
    }

    /// Lists subdirectories of `path` on the node; see `Request::ListDirs`.
    pub fn list_dirs(&mut self, path: &str) -> Result<crate::DirListing> {
        self.call_as(&Request::ListDirs { path: path.into() })
    }

    /// Deletes a run with its step assignments.
    pub fn run_delete(&mut self, workdir: &str, run: &str) -> Result<()> {
        self.call_ok(&Request::RunDelete {
            workdir: workdir.into(),
            run: run.into(),
        })
    }

    /// Queries daemon-owned autonomous intake health and enriched wave-queue status for `workdir`.
    /// Returns `Ok(None)` when an older daemon lacks [`crate::cap::INTAKE_STATUS`] or replies with
    /// an unknown-request error.
    pub fn intake_status(&mut self, workdir: &str) -> Result<Option<crate::IntakeStatus>> {
        if self.lacks(crate::cap::INTAKE_STATUS) {
            return Ok(None);
        }
        match self.call_as(&Request::IntakeStatus {
            workdir: workdir.into(),
        }) {
            Ok(status) => Ok(Some(status)),
            Err(e) if super::is_unknown_request(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Executes a safe intake or wave-pack control action on `workdir`.
    /// Returns an `ERR_UNSUPPORTED` error when an older daemon lacks
    /// [`crate::cap::INTAKE_STATUS`] or replies with an unknown-request error.
    pub fn intake_action(&mut self, workdir: &str, action: crate::IntakeActionKind) -> Result<()> {
        const NO_INTAKE: &str =
            "this daemon does not support intake controls; update it with `protoagent daemon --restart`";
        let unsupported = || {
            anyhow::Error::new(super::DaemonError {
                code: Some(super::ERR_UNSUPPORTED.into()),
                message: NO_INTAKE.into(),
            })
        };
        if self.lacks(crate::cap::INTAKE_STATUS) {
            return Err(unsupported());
        }
        match self.call_ok(&Request::IntakeAction {
            workdir: workdir.into(),
            action,
        }) {
            Ok(()) => Ok(()),
            Err(e) if super::is_unknown_request(&e) => Err(unsupported()),
            Err(e) => Err(e),
        }
    }

    /// The step session `name` is done (or `blocked`).
    pub fn handoff(&mut self, name: &str, blocked: Option<String>) -> Result<()> {
        self.handoff_with_verdict(name, blocked, None)
    }

    /// The step session `name` is done (or `blocked`), optionally with a structured review verdict.
    /// Refuses to send a verdict to a daemon that does not advertise [`crate::cap::HANDOFF_VERDICT`].
    pub fn handoff_with_verdict(
        &mut self,
        name: &str,
        blocked: Option<String>,
        verdict: Option<crate::HandoffVerdict>,
    ) -> Result<()> {
        if verdict.is_some() && (self.caps.is_none() || self.lacks(crate::cap::HANDOFF_VERDICT)) {
            bail!(
                "this daemon does not support handoff verdicts; update it with `protoagent daemon --restart`"
            );
        }
        self.call_ok(&Request::Handoff {
            name: name.into(),
            blocked,
            verdict,
        })
    }

    /// Attaches or updates a metadata link (`key` -> `value`) on the run owning step session `name`.
    pub fn run_link(&mut self, name: &str, key: &str, value: &str) -> Result<()> {
        const OLD: &str =
            "this daemon does not support run links; update it with `protoagent daemon --restart`";
        if self.caps.is_none() || self.lacks(crate::cap::RUN_LINK) {
            bail!(OLD);
        }
        let r = self.call_ok(&Request::RunLink {
            name: name.into(),
            key: key.into(),
            value: value.into(),
        });
        match r {
            Err(e) if super::is_unknown_request(&e) => bail!(OLD),
            r => r,
        }
    }

    /// Sends signal `sig` to the session's process.
    pub fn signal(&mut self, name: &str, sig: i32) -> Result<()> {
        self.call_ok(&Request::Signal {
            name: name.into(),
            sig,
        })
    }

    /// Subscribes to the session list: the connection becomes a stream of full lists, the
    /// first one right away. Blocks in `next_update` until something changes.
    ///
    /// ```no_run
    /// use protoagent_protocol::client::Connection;
    ///
    /// let mut updates = Connection::connect()?.watch()?;
    /// loop {
    ///     let sessions = updates.next_update()?;
    ///     println!("{} sessions", sessions.len());
    /// }
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn watch(mut self) -> Result<WatchStream> {
        self.call_ok(&Request::Watch)?;
        let _ = self.set_io_timeout(None);
        Ok(WatchStream {
            reader: self.reader,
            recv_buf: self.recv_buf,
        })
    }

    /// Opens an incremental delta watch stream (`Request::WatchDelta`). Older daemons reject it;
    /// prefer [`watch_best`](Self::watch_best) for automatic fallback to [`watch`](Self::watch).
    pub fn watch_delta(mut self) -> Result<WatchDeltaStream> {
        self.call_ok(&Request::WatchDelta)?;
        let _ = self.set_io_timeout(None);
        Ok(WatchDeltaStream {
            reader: self.reader,
            recv_buf: self.recv_buf,
        })
    }

    /// Opens [`watch_delta`](Self::watch_delta) when supported, falling back cleanly to legacy
    /// [`watch`](Self::watch) when the daemon lacks `cap::WATCH_DELTA` or replies with an
    /// unknown-request error.
    pub fn watch_best(mut self) -> Result<WatchClient> {
        let mode = if !self.lacks(super::cap::WATCH_DELTA) {
            match self.call_ok(&Request::WatchDelta) {
                Ok(()) => {
                    let _ = self.set_io_timeout(None);
                    WatchClientMode::Delta {
                        sessions: std::collections::BTreeMap::new(),
                    }
                }
                Err(e) if super::is_unknown_request(&e) => {
                    self.call_ok(&Request::Watch)?;
                    let _ = self.set_io_timeout(None);
                    WatchClientMode::Legacy {
                        last_sessions: None,
                        last_projects_gen: None,
                    }
                }
                Err(e) => return Err(e),
            }
        } else {
            self.call_ok(&Request::Watch)?;
            let _ = self.set_io_timeout(None);
            WatchClientMode::Legacy {
                last_sessions: None,
                last_projects_gen: None,
            }
        };
        Ok(WatchClient {
            reader: self.reader,
            recv_buf: self.recv_buf,
            mode,
        })
    }

    /// Attaches to the session's output from the tail; see [`attach_at`](Self::attach_at).
    ///
    /// ```no_run
    /// use protoagent_protocol::client::Connection;
    ///
    /// let conn = Connection::connect()?;
    /// let mut att = conn.attach("build")?;
    /// att.send_input(b"ls\r")?;
    /// let mut out = std::io::stdout();
    /// loop {
    ///     att.pump(&mut out)?; // output to stdout, events returned
    ///     std::thread::sleep(std::time::Duration::from_millis(10));
    /// }
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    pub fn attach(self, name: &str) -> Result<AttachStream> {
        self.attach_at(name, 0)
    }

    /// Attach: queues the ack and history tail, then spawns a socket reader thread.
    /// With a cursor, the daemon sends output after `after_off` (or `Gap` + full tail).
    ///
    /// The connection becomes a dedicated attach stream: no more requests can be sent on it.
    pub fn attach_at(self, name: &str, after_off: u64) -> Result<AttachStream> {
        self.attach_with(name, after_off, false)
    }

    /// `attach_at` that asks for a headless session's feed snapshot in place of its raw log
    /// (see `Request::Attach::feed`).
    pub fn attach_with(self, name: &str, after_off: u64, feed: bool) -> Result<AttachStream> {
        self.attach_mode(name, after_off, feed, crate::AttachMode::Interactive)
    }

    /// `attach_with` with an explicit [`crate::AttachMode`].
    pub fn attach_mode(
        mut self,
        name: &str,
        after_off: u64,
        feed: bool,
        mode: crate::AttachMode,
    ) -> Result<AttachStream> {
        let _ = self.set_io_timeout(None);
        self.send(&Request::Attach {
            name: name.into(),
            after_off,
            feed,
            mode,
        })?;

        let (tx, rx) = crossbeam_channel::bounded::<AttachFrame>(ATTACH_CHANNEL_CAP);
        loop {
            let (binary, payload) = read_frame(&mut self.reader)?;
            if binary {
                if tx.try_send(AttachFrame::Output(payload)).is_err() {
                    bail!("attach handshake buffer overflow");
                }
                continue;
            }
            if let Some(ev) = parse_event(&payload) {
                if tx.try_send(AttachFrame::Event(ev)).is_err() {
                    bail!("attach handshake buffer overflow");
                }
                continue;
            }
            let resp: Response = serde_json::from_slice(&payload)?;
            if !resp.ok {
                return Err(super::DaemonError::from_response(resp, "attach failed").into());
            }
            break;
        }

        // Move the buffered reader directly into the reader thread so no already-buffered tail or
        // live frames are lost across the handoff.
        let mut r = self.reader;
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
                        if tx.send(frame).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            })
            .context("spawn attach-reader thread")?;

        Ok(AttachStream {
            rx,
            stream: self.stream,
            unsent: VecDeque::new(),
            cursor: 0,
        })
    }
}

/// Bounded capacity of the client-side attach frame queue.
///
/// Prevents unbounded client memory growth if a consumer stalls while staying large enough to
/// absorb big tail snapshots and live output bursts without stalling the socket reader thread.
const ATTACH_CHANNEL_CAP: usize = 4096;

/// Error returned by [`AttachStream`] once the reader thread observes EOF or disconnects.
#[derive(Debug)]
struct StreamClosed;

impl std::fmt::Display for StreamClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("connection closed")
    }
}

impl std::error::Error for StreamClosed {}

const NO_STEPS: &str = "it cannot run pipeline steps of other nodes: update protoagent there";

fn step_error(e: anyhow::Error) -> anyhow::Error {
    if super::is_unknown_request(&e) {
        anyhow::anyhow!(NO_STEPS)
    } else {
        e
    }
}

/// True when `err` came from an [`AttachStream`] closing cleanly (reader disconnected / EOF).
pub fn is_connection_closed(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.is::<StreamClosed>())
}

/// Parses an attach connection event (JSON frame tagged with `type`); `None` if not an event.
fn parse_event(payload: &[u8]) -> Option<AttachEvent> {
    serde_json::from_slice(payload).ok()
}

/// A JSON event on an attach stream; the same type the daemon sends.
pub use crate::AttachEvent;

/// One frame queued by the attach reader thread.
pub enum AttachFrame {
    Output(Vec<u8>),
    Event(AttachEvent),
}

/// Attach stream consumer: writes output to `sink` (typically stdout) and returns events.
///
/// Returned by [`Connection::attach`]; `cursor` is the daemon log offset to pass to
/// [`Connection::attach_at`] when reconnecting.
pub struct AttachStream {
    rx: Receiver<AttachFrame>,
    stream: UnixStream,
    /// frames the daemon has not taken yet: it stops reading a client whose session does not
    /// read its input
    unsent: VecDeque<u8>,
    pub cursor: u64,
}

impl Drop for AttachStream {
    fn drop(&mut self) {
        // Wake `attach-reader` blocked in `read_frame` and notify the daemon's input thread
        // immediately so neither side leaks a thread or socket until the next output frame.
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// Upper bound on unsent input/resize bytes buffered on an [`AttachStream`] while the daemon
/// is not draining its socket.
pub const MAX_UNSENT_BYTES: usize = 8 << 20;

impl AttachStream {
    /// Non-blocking poll. Writes output to `sink`; returns events as `Ok(Some)`.
    /// Flushes `sink` once per batch after draining queued output frames.
    pub fn pump<W: Write>(&mut self, sink: &mut W) -> Result<Option<AttachEvent>> {
        let mut wrote = false;
        let res = self.drain(|data| {
            sink.write_all(data)?;
            wrote = true;
            Ok(())
        });
        if wrote {
            sink.flush().ok();
        }
        res
    }

    /// Non-blocking poll delivering output through a callback (for UI workers).
    pub fn pump_with(&mut self, mut on_output: impl FnMut(&[u8])) -> Result<Option<AttachEvent>> {
        self.drain(|data| {
            on_output(data);
            Ok(())
        })
    }

    /// Queued output to `on_output` until an event (returned) or an empty queue; a failed
    /// `on_output` stops at once and leaves the rest queued.
    fn drain(
        &mut self,
        mut on_output: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<Option<AttachEvent>> {
        // a failure means the daemon hung up: what it said before that is still in `rx`
        let _ = self.flush_unsent();
        loop {
            match self.rx.try_recv() {
                Ok(AttachFrame::Output(data)) => {
                    self.cursor += data.len() as u64;
                    on_output(&data)?;
                }
                Ok(AttachFrame::Event(ev)) => return Ok(Some(self.track(ev))),
                Err(crossbeam_channel::TryRecvError::Empty) => return Ok(None),
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    return Err(StreamClosed.into());
                }
            }
        }
    }

    /// History tail was read up to `TailEnd`, after which `cursor` tracks the daemon log offset.
    fn track(&mut self, ev: AttachEvent) -> AttachEvent {
        if let AttachEvent::TailEnd { offset } = ev {
            self.cursor = offset;
        }
        ev
    }

    /// Blocks until an attach frame arrives or `other` has a message (does not consume either).
    pub fn wait_ready<T>(&self, other: &Receiver<T>, timeout: std::time::Duration) {
        let mut sel = crossbeam_channel::Select::new();
        sel.recv(&self.rx);
        sel.recv(other);
        let _ = sel.ready_timeout(timeout);
    }

    /// Sends keystrokes to the session as a binary frame. Never waits: what the daemon does not
    /// take now is kept, and each `pump` sends more of it (see [`Self::has_unsent`]).
    /// Returns an error once the unsent buffer would exceed [`MAX_UNSENT_BYTES`].
    pub fn send_input(&mut self, data: &[u8]) -> Result<()> {
        self.check_unsent_room(data.len().saturating_add(5))?;
        write_frame(&mut self.unsent, data, true)?;
        self.flush_unsent()
    }

    fn check_unsent_room(&mut self, incoming: usize) -> Result<()> {
        if !self.unsent.is_empty() {
            let _ = self.flush_unsent();
        }
        if self.unsent.len().saturating_add(incoming) > MAX_UNSENT_BYTES {
            bail!("attach input buffer full ({} bytes)", self.unsent.len());
        }
        Ok(())
    }

    /// Input or resizes still wait for the daemon: call `pump` again soon.
    pub fn has_unsent(&self) -> bool {
        !self.unsent.is_empty()
    }

    fn flush_unsent(&mut self) -> Result<()> {
        while !self.unsent.is_empty() && protoagent_sys::socket_writable(self.stream.as_fd()) {
            let (head, _) = self.unsent.as_slices();
            let head = &head[..head.len().min(protoagent_sys::SOCKET_WRITE_ROOM)];
            match self.stream.write(head) {
                Ok(n) => drop(self.unsent.drain(..n)),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                // the rest stays: it was not sent
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Tells the daemon the terminal size changed.
    pub fn send_resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let payload = serde_json::to_vec(&serde_json::json!({
            "type": "resize", "cols": cols, "rows": rows
        }))?;
        self.check_unsent_room(payload.len().saturating_add(5))?;
        write_frame(&mut self.unsent, &payload, false)?;
        self.flush_unsent()
    }
}

fn read_json_into<R: std::io::Read, T: serde::de::DeserializeOwned>(
    r: &mut R,
    buf: &mut Vec<u8>,
) -> Result<T> {
    let _ = read_frame_into(r, buf)?;
    let v = serde_json::from_slice(buf)?;
    shrink_buf(buf);
    Ok(v)
}

/// A connection subscribed to session list updates; returned by [`Connection::watch`].
pub struct WatchStream {
    reader: BufReader<UnixStream>,
    recv_buf: Vec<u8>,
}

impl WatchStream {
    /// The next session list; an error means the daemon went away.
    pub fn next_update(&mut self) -> Result<Vec<SessionInfo>> {
        Ok(self.next_full()?.sessions)
    }

    /// The next frame whole, with the project generation.
    pub fn next_full(&mut self) -> Result<super::SessionsUpdate> {
        read_json_into(&mut self.reader, &mut self.recv_buf)
    }
}

/// A connection subscribed to incremental delta watch updates; returned by
/// [`Connection::watch_delta`].
pub struct WatchDeltaStream {
    reader: BufReader<UnixStream>,
    recv_buf: Vec<u8>,
}

impl WatchDeltaStream {
    /// The next delta frame or idle keepalive ping; an error means the daemon went away.
    pub fn next_frame(&mut self) -> Result<super::WatchDeltaFrame> {
        read_json_into(&mut self.reader, &mut self.recv_buf)
    }
}

/// Event yielded by [`WatchClient::next_event`].
#[derive(Debug, Clone)]
pub enum WatchEvent {
    /// Session list and/or revision tokens changed.
    /// `sessions` is `Some` on initial snapshot or when sessions actually changed; `None`
    /// when only revision tokens moved. Each entry is an [`Arc`] so delta updates share
    /// unchanged [`SessionInfo`] allocations with zero deep-clones.
    Update {
        sessions: Option<Vec<Arc<SessionInfo>>>,
        revisions: super::WatchRevisions,
    },
    /// Idle keepalive (no state change).
    Keepalive,
}

enum WatchClientMode {
    Delta {
        sessions: std::collections::BTreeMap<String, Arc<SessionInfo>>,
    },
    Legacy {
        last_sessions: Option<Vec<Arc<SessionInfo>>>,
        last_projects_gen: Option<u64>,
    },
}

/// Watch client supporting incremental `WatchDelta` with automatic fallback to legacy `Watch`.
pub struct WatchClient {
    reader: BufReader<UnixStream>,
    recv_buf: Vec<u8>,
    mode: WatchClientMode,
}

impl WatchClient {
    /// True when the connection negotiated the incremental `WatchDelta` stream.
    pub fn is_delta(&self) -> bool {
        matches!(self.mode, WatchClientMode::Delta { .. })
    }

    /// Reads the next event from the watch stream; an error means the daemon went away.
    pub fn next_event(&mut self) -> Result<WatchEvent> {
        match &mut self.mode {
            WatchClientMode::Delta { sessions } => {
                let frame: super::WatchDeltaFrame =
                    read_json_into(&mut self.reader, &mut self.recv_buf)?;
                match frame {
                    super::WatchDeltaFrame::Ping => Ok(WatchEvent::Keepalive),
                    super::WatchDeltaFrame::Snapshot {
                        sessions: list,
                        projects_gen,
                        health_rev,
                        machine_rev,
                        github_rev,
                        linear_rev,
                    } => {
                        sessions.clear();
                        for info in list {
                            sessions.insert(info.name.clone(), Arc::new(info));
                        }
                        Ok(WatchEvent::Update {
                            sessions: Some(sessions.values().cloned().collect()),
                            revisions: super::WatchRevisions {
                                projects_gen: Some(projects_gen),
                                health_rev: Some(health_rev),
                                machine_rev: Some(machine_rev),
                                github_rev: Some(github_rev),
                                linear_rev: Some(linear_rev),
                            },
                        })
                    }
                    super::WatchDeltaFrame::Delta {
                        changed,
                        removed,
                        projects_gen,
                        health_rev,
                        machine_rev,
                        github_rev,
                        linear_rev,
                    } => {
                        let any_session = !changed.is_empty() || !removed.is_empty();
                        for name in removed {
                            sessions.remove(&name);
                        }
                        for info in changed {
                            sessions.insert(info.name.clone(), Arc::new(info));
                        }
                        Ok(WatchEvent::Update {
                            sessions: any_session.then(|| sessions.values().cloned().collect()),
                            revisions: super::WatchRevisions {
                                projects_gen: Some(projects_gen),
                                health_rev: Some(health_rev),
                                machine_rev: Some(machine_rev),
                                github_rev: Some(github_rev),
                                linear_rev: Some(linear_rev),
                            },
                        })
                    }
                }
            }
            WatchClientMode::Legacy {
                last_sessions,
                last_projects_gen,
            } => {
                let u: super::SessionsUpdate =
                    read_json_into(&mut self.reader, &mut self.recv_buf)?;
                let sessions_changed = last_sessions.as_ref().is_none_or(|prev| {
                    prev.len() != u.sessions.len()
                        || prev.iter().zip(&u.sessions).any(|(a, b)| a.as_ref() != b)
                });
                let gen_changed = *last_projects_gen != u.projects_gen;
                if !sessions_changed && !gen_changed {
                    return Ok(WatchEvent::Keepalive);
                }
                *last_projects_gen = u.projects_gen;
                let sessions = if sessions_changed {
                    let wrapped: Vec<Arc<SessionInfo>> =
                        u.sessions.into_iter().map(Arc::new).collect();
                    *last_sessions = Some(wrapped.clone());
                    Some(wrapped)
                } else {
                    None
                };
                Ok(WatchEvent::Update {
                    sessions,
                    revisions: super::WatchRevisions {
                        projects_gen: u.projects_gen,
                        ..Default::default()
                    },
                })
            }
        }
    }
}

/// Converts a semantic permission decision to the legacy Claude payload, rejecting ACP-only
/// variants with `ERR_UNSUPPORTED` rather than sending `null`.
fn legacy_claude_permission(decision: &super::PermissionDecision) -> Result<serde_json::Value> {
    let v = decision.to_legacy_claude();
    if v.is_null() {
        return Err(anyhow::Error::new(super::DaemonError {
            code: Some(super::ERR_UNSUPPORTED.into()),
            message: "daemon does not support ACP permission decision".into(),
        }));
    }
    Ok(v)
}

/// Converts a semantic session control to the legacy Claude payload, rejecting ACP-only
/// variants with `ERR_UNSUPPORTED` rather than sending `null`.
fn legacy_claude_control(control: &super::SessionControl) -> Result<serde_json::Value> {
    let v = control.to_legacy_claude();
    if v.is_null() {
        return Err(anyhow::Error::new(super::DaemonError {
            code: Some(super::ERR_UNSUPPORTED.into()),
            message: format!("daemon does not support control `{}`", control.label()),
        }));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_when_the_binary_is_replaced() {
        let dir = std::env::temp_dir().join(format!("pa-stale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("protoagent d");
        std::fs::write(&bin, "v1").unwrap();
        let record = |p: &std::path::Path| format!("42\n{} {}\n", exe_id(p).unwrap(), p.display());
        let before = record(&bin);
        assert!(!stale_record(&before, Some(&bin)));
        assert!(!stale_record(&before, None));
        // versioned install (e.g. Homebrew Cellar): old binary stays on disk, sibling points to new
        let v2_bin = dir.join("protoagentd-v2");
        std::fs::write(&v2_bin, "v2").unwrap();
        assert!(stale_record(&before, Some(&v2_bin)));
        // missing sibling falls back to checking the recorded path
        assert!(!stale_record(&before, Some(&dir.join("missing"))));
        // install: a new file renamed over the old one
        let tmp = dir.join("new");
        std::fs::write(&tmp, "v2").unwrap();
        std::fs::rename(&tmp, &bin).unwrap();
        assert!(stale_record(&before, Some(&bin)));
        assert!(!stale_record(&record(&bin), Some(&bin)));
        // removed binary is stale too
        std::fs::remove_file(&bin).unwrap();
        assert!(stale_record(&before, None));
        // pid-only file comes from an older build; "-" means identity unknown
        assert!(stale_record("42\n", None));
        assert!(!stale_record("42\n-\n", Some(&v2_bin)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unparsed_request_error_answers_the_call() {
        // an old daemon answers an action it does not know with id 0
        let (stream, mut daemon) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let _ = read_frame(&mut daemon);
            write_json(
                &mut daemon,
                &super::super::Response {
                    error: Some("unknown variant".into()),
                    ..Default::default()
                },
            )
        });
        let mut conn = test_conn(stream);
        let e = conn.screen("s", 5).unwrap_err();
        assert!(e.to_string().contains("unknown variant"));
    }

    /// A fake daemon that answers the next request with `ok` and `data`.
    fn answer(data: Option<serde_json::Value>) -> Connection {
        let (stream, mut daemon) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let (_, req) = read_frame(&mut daemon).unwrap();
            let req: serde_json::Value = serde_json::from_slice(&req).unwrap();
            let resp = super::super::Response {
                id: req["id"].as_u64().unwrap(),
                ok: true,
                data,
                ..Default::default()
            };
            write_json(&mut daemon, &resp)
        });
        test_conn(stream)
    }

    fn test_conn(stream: UnixStream) -> Connection {
        let reader = BufReader::new(stream.try_clone().unwrap());
        Connection {
            stream,
            reader,
            send_buf: Vec::new(),
            recv_buf: Vec::new(),
            next: 0,
            caps: None,
        }
    }

    #[test]
    fn session_reply_decode_error_is_an_error() {
        let bad = answer(Some(serde_json::json!({"name": 7}))).create("s", "claude", "/w");
        assert!(bad.is_err(), "{bad:?}");
        assert!(answer(None).ensure("s", "claude", "/w", None).is_err());
        let info = SessionInfo {
            name: "s".into(),
            ..Default::default()
        };
        let good = answer(Some(serde_json::to_value(&info).unwrap()))
            .fork("s", "claude", "/w", "x")
            .unwrap();
        assert_eq!(good.name, "s");
        assert!(answer(Some(serde_json::json!([])))
            .list()
            .unwrap()
            .is_empty());
    }

    /// A daemon from before the step requests: named in the caps, or only seen by its answer.
    #[test]
    fn step_requests_tell_an_old_daemon_apart() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut conn = test_conn(a);
        std::thread::spawn(move || {
            let mut r = BufReader::new(b.try_clone().unwrap());
            let mut w = b;
            while let Ok(req) = read_json::<_, serde_json::Value>(&mut r) {
                let error = format!("unknown variant `{}`", req["action"].as_str().unwrap());
                let resp = serde_json::json!({"id": req["id"], "ok": false, "error": error});
                write_json(&mut w, &resp).unwrap();
            }
        });
        assert!(conn.step_support().is_ok(), "caps unknown: try it");
        for e in [
            conn.step_start(Default::default()).unwrap_err(),
            conn.step_poll("t").unwrap_err(),
            conn.step_drop("t", true).unwrap_err(),
        ] {
            assert_eq!(e.to_string(), NO_STEPS);
        }
        conn.caps = Some(vec![]);
        assert_eq!(conn.step_support().unwrap_err().to_string(), NO_STEPS);
    }

    /// The daemon stops reading a client whose session does not read its input: the client
    /// goes on, and everything it sent arrives whole once the daemon reads again.
    #[test]
    fn attach_input_never_waits_for_the_daemon() {
        let (stream, mut daemon) = UnixStream::pair().unwrap();
        let ack = super::super::Response {
            id: 1,
            ok: true,
            ..Default::default()
        };
        write_json(&mut daemon, &ack).unwrap();
        let mut att = test_conn(stream).attach("s").unwrap();
        let t0 = std::time::Instant::now();
        for i in 0..40u8 {
            att.send_input(&vec![i; 100_000]).unwrap();
        }
        att.send_resize(80, 24).unwrap();
        assert!(att.has_unsent());
        assert!(t0.elapsed() < Duration::from_secs(2), "the client waited");
        write_json(&mut daemon, &AttachEvent::TailEnd { offset: 7 }).unwrap();
        while att.pump(&mut std::io::sink()).unwrap().is_none() {
            assert!(t0.elapsed() < Duration::from_secs(5), "output is stuck");
        }

        let server = std::thread::spawn(move || {
            read_frame(&mut daemon).unwrap(); // the attach request
            for i in 0..40u8 {
                assert_eq!(read_frame(&mut daemon).unwrap(), (true, vec![i; 100_000]));
            }
            assert!(!read_frame(&mut daemon).unwrap().0, "then the resize");
            daemon
        });
        while att.has_unsent() {
            att.pump(&mut std::io::sink()).unwrap();
            assert!(t0.elapsed() < Duration::from_secs(20), "input is stuck");
            std::thread::sleep(Duration::from_millis(1));
        }
        server.join().unwrap();
    }

    #[test]
    fn attach_stream_drop_closes_socket() {
        let (stream, mut daemon) = UnixStream::pair().unwrap();
        let (eof_tx, eof_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (_, req) = read_frame(&mut daemon).unwrap();
            let req: serde_json::Value = serde_json::from_slice(&req).unwrap();
            write_json(
                &mut daemon,
                &super::super::Response {
                    id: req["id"].as_u64().unwrap(),
                    ok: true,
                    ..Default::default()
                },
            )
            .unwrap();
            write_json(&mut daemon, &AttachEvent::TailEnd { offset: 0 }).unwrap();
            let eof = read_frame(&mut daemon).is_err();
            let _ = eof_tx.send(eof);
        });
        let conn = test_conn(stream);
        let mut att = conn.attach("s").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            assert!(std::time::Instant::now() < deadline, "TailEnd never came");
            if matches!(
                att.pump(&mut std::io::sink()),
                Ok(Some(AttachEvent::TailEnd { .. }))
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(att);
        assert!(
            eof_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "daemon should observe EOF after AttachStream drop"
        );
        server.join().unwrap();
    }

    #[test]
    fn attach_pump_flushes_once_per_batch() {
        struct CountingSink {
            bytes: Vec<u8>,
            flushes: usize,
        }
        impl std::io::Write for CountingSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }

        let (stream, mut daemon) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let (_, req) = read_frame(&mut daemon).unwrap();
            let req: serde_json::Value = serde_json::from_slice(&req).unwrap();
            write_json(
                &mut daemon,
                &super::super::Response {
                    id: req["id"].as_u64().unwrap(),
                    ok: true,
                    ..Default::default()
                },
            )
            .unwrap();
            write_frame(&mut daemon, b"one", true).unwrap();
            write_frame(&mut daemon, b"two", true).unwrap();
            write_frame(&mut daemon, b"three", true).unwrap();
            write_json(&mut daemon, &AttachEvent::TailEnd { offset: 11 }).unwrap();
        });
        let mut att = test_conn(stream).attach("s").unwrap();
        // Wait until all frames arrive in the client channel so pump drains them as one batch.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while att.rx.len() < 4 {
            assert!(std::time::Instant::now() < deadline, "frames never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut sink = CountingSink {
            bytes: Vec::new(),
            flushes: 0,
        };
        let ev = att.pump(&mut sink).unwrap();
        assert!(matches!(ev, Some(AttachEvent::TailEnd { offset: 11 })));
        assert_eq!(sink.bytes, b"onetwothree");
        assert_eq!(sink.flushes, 1);
        server.join().unwrap();
    }

    #[test]
    fn attach_send_input_rejects_when_unsent_exceeds_limit() {
        let (stream, mut daemon) = UnixStream::pair().unwrap();
        let ack = super::super::Response {
            id: 1,
            ok: true,
            ..Default::default()
        };
        write_json(&mut daemon, &ack).unwrap();
        let mut att = test_conn(stream).attach("s").unwrap();
        let chunk = vec![b'x'; 512 * 1024];
        let mut rejected = false;
        for _ in 0..32 {
            if let Err(err) = att.send_input(&chunk) {
                assert!(
                    err.to_string().contains("attach input buffer full"),
                    "unexpected error: {err}"
                );
                rejected = true;
                break;
            }
        }
        assert!(
            rejected,
            "expected send_input to reject past MAX_UNSENT_BYTES"
        );
        assert!(att.unsent.len() <= MAX_UNSENT_BYTES);
    }

    #[test]
    fn watch_client_delta_shares_arc_for_unchanged_sessions() {
        let mk = |name: &str, peak_kb: u64| SessionInfo {
            name: name.into(),
            peak_kb,
            ..Default::default()
        };
        let (stream, mut daemon) = UnixStream::pair().unwrap();
        let writer = std::thread::spawn(move || {
            write_json(
                &mut daemon,
                &super::super::WatchDeltaFrame::Snapshot {
                    sessions: vec![mk("alpha", 100), mk("beta", 200), mk("gamma", 300)],
                    projects_gen: 1,
                    health_rev: 1,
                    machine_rev: 1,
                    github_rev: 0,
                    linear_rev: 0,
                },
            )
            .unwrap();
            // Update only `beta`; `alpha` and `gamma` must keep their Arc allocations.
            write_json(
                &mut daemon,
                &super::super::WatchDeltaFrame::Delta {
                    changed: vec![mk("beta", 250)],
                    removed: vec![],
                    projects_gen: 1,
                    health_rev: 1,
                    machine_rev: 1,
                    github_rev: 0,
                    linear_rev: 0,
                },
            )
            .unwrap();
            // Remove `gamma`; `alpha` and updated `beta` must keep their Arc allocations.
            write_json(
                &mut daemon,
                &super::super::WatchDeltaFrame::Delta {
                    changed: vec![],
                    removed: vec!["gamma".into()],
                    projects_gen: 1,
                    health_rev: 1,
                    machine_rev: 1,
                    github_rev: 0,
                    linear_rev: 0,
                },
            )
            .unwrap();
            // Revision-only delta returns `sessions: None`.
            write_json(
                &mut daemon,
                &super::super::WatchDeltaFrame::Delta {
                    changed: vec![],
                    removed: vec![],
                    projects_gen: 2,
                    health_rev: 1,
                    machine_rev: 1,
                    github_rev: 0,
                    linear_rev: 0,
                },
            )
            .unwrap();
        });

        let mut client = WatchClient {
            reader: BufReader::new(stream),
            recv_buf: Vec::new(),
            mode: WatchClientMode::Delta {
                sessions: std::collections::BTreeMap::new(),
            },
        };

        let snap = match client.next_event().unwrap() {
            WatchEvent::Update {
                sessions: Some(s), ..
            } => s,
            other => panic!("expected snapshot update, got {other:?}"),
        };
        assert_eq!(snap.len(), 3);

        let d1 = match client.next_event().unwrap() {
            WatchEvent::Update {
                sessions: Some(s), ..
            } => s,
            other => panic!("expected delta1 update, got {other:?}"),
        };
        assert_eq!(d1.len(), 3);
        assert!(Arc::ptr_eq(&snap[0], &d1[0]), "alpha should reuse Arc");
        assert!(!Arc::ptr_eq(&snap[1], &d1[1]), "beta should get a new Arc");
        assert_eq!(d1[1].peak_kb, 250);
        assert!(Arc::ptr_eq(&snap[2], &d1[2]), "gamma should reuse Arc");

        let d2 = match client.next_event().unwrap() {
            WatchEvent::Update {
                sessions: Some(s), ..
            } => s,
            other => panic!("expected delta2 update, got {other:?}"),
        };
        assert_eq!(d2.len(), 2);
        assert!(Arc::ptr_eq(&d1[0], &d2[0]), "alpha should still reuse Arc");
        assert!(Arc::ptr_eq(&d1[1], &d2[1]), "beta should reuse Arc");

        match client.next_event().unwrap() {
            WatchEvent::Update {
                sessions: None,
                revisions,
            } => assert_eq!(revisions.projects_gen, Some(2)),
            other => panic!("expected revision-only update, got {other:?}"),
        }

        writer.join().unwrap();
    }

    #[test]
    fn intake_client_handles_missing_cap_unknown_request_and_ok() {
        use crate::{IntakeActionKind, IntakeState, IntakeStatus};

        // Case 1: older daemon advertising caps without `intake_status` sends no request.
        let (stream, _daemon) = UnixStream::pair().unwrap();
        let mut conn = test_conn(stream);
        conn.caps = Some(vec![crate::cap::PIPELINES.into()]);
        assert_eq!(conn.intake_status("/proj").unwrap(), None);
        let err = conn
            .intake_action("/proj", IntakeActionKind::PauseIntake)
            .unwrap_err();
        assert!(crate::is_unsupported(&err), "{err:#}");

        // Case 2: older daemon with `caps: None` replies with unknown variant.
        let (a, b) = UnixStream::pair().unwrap();
        let srv = std::thread::spawn(move || {
            let mut r = BufReader::new(b.try_clone().unwrap());
            let mut w = b;
            let mut seen = Vec::new();
            while let Ok(req) = read_json::<_, serde_json::Value>(&mut r) {
                let action = req["action"].as_str().unwrap().to_string();
                seen.push(action.clone());
                let resp = serde_json::json!({
                    "id": req["id"],
                    "ok": false,
                    "error": format!("unknown variant `{action}`")
                });
                write_json(&mut w, &resp).unwrap();
            }
            seen
        });
        let mut conn = test_conn(a);
        assert_eq!(conn.intake_status("/proj").unwrap(), None);
        let err = conn
            .intake_action("/proj", IntakeActionKind::ResumeIntake)
            .unwrap_err();
        assert!(crate::is_unsupported(&err), "{err:#}");
        drop(conn);
        assert_eq!(srv.join().unwrap(), ["intake_status", "intake_action"]);

        // Case 3: modern daemon returns populated IntakeStatus and ok for IntakeAction.
        let (a, b) = UnixStream::pair().unwrap();
        let srv = std::thread::spawn(move || {
            let mut r = BufReader::new(b.try_clone().unwrap());
            let mut w = b;
            let req1: serde_json::Value = read_json(&mut r).unwrap();
            assert_eq!(req1["action"], "intake_status");
            assert_eq!(req1["workdir"], "/proj");
            let status = IntakeStatus {
                state: IntakeState::Active,
                has_triggers_file: true,
                active_runs: 1,
                max_concurrent_runs: 2,
                ..Default::default()
            };
            write_json(
                &mut w,
                &super::super::Response {
                    id: req1["id"].as_u64().unwrap(),
                    ok: true,
                    data: Some(serde_json::to_value(&status).unwrap()),
                    ..Default::default()
                },
            )
            .unwrap();
            let req2: serde_json::Value = read_json(&mut r).unwrap();
            assert_eq!(req2["action"], "intake_action");
            assert_eq!(req2["intake_action"]["kind"], "pause_pack");
            assert_eq!(req2["intake_action"]["slug"], "epic-a");
            write_json(
                &mut w,
                &super::super::Response {
                    id: req2["id"].as_u64().unwrap(),
                    ok: true,
                    ..Default::default()
                },
            )
            .unwrap();
        });
        let mut conn = test_conn(a);
        conn.caps = Some(vec![crate::cap::INTAKE_STATUS.into()]);
        let got = conn.intake_status("/proj").unwrap().expect("some status");
        assert_eq!(got.state, IntakeState::Active);
        assert!(got.has_triggers_file);
        assert_eq!((got.active_runs, got.max_concurrent_runs), (1, 2));
        conn.intake_action(
            "/proj",
            IntakeActionKind::PausePack {
                slug: "epic-a".into(),
            },
        )
        .unwrap();
        srv.join().unwrap();
    }
}
