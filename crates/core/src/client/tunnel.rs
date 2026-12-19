//! The SSH tunnel to one node: `ssh -N -L <local.sock>:<remote.sock> <host>`, restarted with
//! backoff, killed when the [`Tunnel`] drops or the node leaves `nodes.json`.
//!
//! Every (re)connect first runs `protoagent node-info` on the node: it starts the node's
//! daemon if it is down (after a reboot, say) and catches a version change. A [`Connection`]
//! opened on [`Tunnel::sock`] is its own channel inside the one SSH session.
//!
//! ```no_run
//! let home = protoagent_core::paths::home();
//! let node = protoagent_core::client::nodes::get(&home, "gpu-box")?;
//! let tunnel = protoagent_core::client::tunnel::Tunnel::start(&home, node, true);
//! tunnel.wait_connected(std::time::Duration::from_secs(30)).map_err(|s| anyhow::anyhow!(s.word()))?;
//! let sessions = tunnel.connect()?.list()?;
//! # let _ = sessions;
//! # Ok::<(), anyhow::Error>(())
//! ```

use crate::client::nodes::{self, Node, NodeInfo, NodeState};
use anyhow::{bail, Result};
use protoagent_protocol::client::Connection;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Retries 1..=5 back off 1, 2, 4, 8, 16 s ("reconnecting"); then once a minute ("offline").
const FAST_TRIES: u32 = 5;
const SLOW_RETRY: u64 = 60;
const UP_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a new `ssh -N` gets to answer: [`UP_TIMEOUT`], or three times what the probe's
/// login took, so a slow link (seconds per round trip) still comes up.
pub(crate) fn up_timeout(probe: Duration) -> Duration {
    UP_TIMEOUT.max(probe * 3)
}
/// A tunnel's local end accepts even when ssh or the node's daemon is stuck: every handshake
/// through it is bounded.
const HANDSHAKE: Duration = Duration::from_secs(5);
/// While up, the node's daemon is checked this often (in 200 ms ticks): ssh alone stays up
/// when that daemon dies, and only a reconnect (`node-info`) starts it again.
const HEALTH_TICKS: u64 = 25;
/// Failed checks in a row before the tunnel is taken down.
const HEALTH_FAILS: u32 = 2;
/// Skip redundant handshake probes when Watch or RPC traffic arrived within this window.
const ACTIVITY_FRESH_MS: u64 = 10_000;
/// ssh's stderr kept for `classify`.
const ERR_TAIL: usize = 4096;

fn now_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

fn is_activity_fresh(last_ms: u64, now_ms: u64) -> bool {
    last_ms != 0 && now_ms.saturating_sub(last_ms) <= ACTIVITY_FRESH_MS
}

enum Cmd {
    Retry,
    Stop,
}

pub struct Tunnel {
    id: String,
    host: String,
    sock: PathBuf,
    state: Arc<Mutex<NodeState>>,
    info: Arc<Mutex<Option<NodeInfo>>>,
    last_activity: Arc<AtomicU64>,
    cmd: Sender<Cmd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Tunnel {
    /// Starts supervising. `saved`: the node is in `nodes.json`, and the tunnel ends once it
    /// is removed from there; false for the add-node check. `home` holds `nodes.json` and
    /// the local end of the tunnel.
    pub fn start(home: &Path, node: Node, saved: bool) -> Tunnel {
        Self::start_probed(home, node, saved, None)
    }

    /// [`Tunnel::start`] whose first connect skips `node-info`: `probed` is its answer and
    /// how long it took, from a probe the caller just ran.
    pub(crate) fn start_probed(
        home: &Path,
        node: Node,
        saved: bool,
        probed: Option<(NodeInfo, Duration)>,
    ) -> Tunnel {
        let sock = nodes::local_sock(home, &node.id);
        let state = Arc::new(Mutex::new(NodeState::Connecting));
        let info = Arc::new(Mutex::new(None));
        let last_activity = Arc::new(AtomicU64::new(0));
        let (cmd, rx) = channel();
        let sup = Supervisor {
            node: node.clone(),
            saved,
            home: home.to_path_buf(),
            seen: Default::default(),
            probed: std::cell::Cell::new(probed),
            sock: sock.clone(),
            state: state.clone(),
            info: info.clone(),
            last_activity: last_activity.clone(),
            rx,
        };
        let thread = std::thread::Builder::new()
            .name(format!("tunnel-{}", node.id))
            .spawn(move || sup.run())
            .ok();
        Tunnel {
            id: node.id,
            host: node.host,
            sock,
            state,
            info,
            last_activity,
            cmd,
            thread,
        }
    }

    /// The local end; a [`Connection`] to it reaches the node's daemon.
    pub fn sock(&self) -> &Path {
        &self.sock
    }

    pub fn state(&self) -> NodeState {
        self.state.lock().unwrap().clone()
    }

    /// What `ssh` gets for this node.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// What the node said on the last connect (its version); None until a probe passed, or
    /// while another process keeps the tunnel up.
    pub fn info(&self) -> Option<NodeInfo> {
        self.info.lock().unwrap().clone()
    }

    /// Records confirmed traffic (e.g. Watch heartbeat or successful RPC) so the supervisor
    /// skips redundant 5 s handshake probes while the link is demonstrably alive.
    pub fn note_activity(&self) {
        self.last_activity.store(now_ms(), Ordering::Relaxed);
    }

    /// "Retry now" / "Test again": skip the backoff, or retry a state that waits for the user.
    pub fn retry_now(&self) {
        let _ = self.cmd.send(Cmd::Retry);
    }

    /// Waits for [`NodeState::Connected`]; a state that needs the user ends the wait at once.
    pub fn wait_connected(&self, timeout: Duration) -> Result<(), NodeState> {
        let deadline = Instant::now() + timeout;
        loop {
            let st = self.state();
            if st == NodeState::Connected {
                return Ok(());
            }
            if st.needs_user() || Instant::now() >= deadline {
                return Err(st);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A connection to the node's daemon. Refused while the tunnel is not up, so nothing a
    /// caller sends waits in a buffer for a reconnect.
    pub fn connect(&self) -> Result<Connection> {
        let st = self.state();
        if st != NodeState::Connected {
            bail!("node {} is {}: {}", self.id, st.word(), st.detail());
        }
        Connection::connect_to_within(&self.sock, HANDSHAKE)
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.cmd.send(Cmd::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// The far end answers a handshake through `sock` in time.
fn answers(sock: &Path) -> bool {
    Connection::connect_to_within(sock, HANDSHAKE).is_ok()
}

/// Reads ssh's stderr as it comes and keeps its tail for `classify`. Unread, the pipe fills
/// (ssh writes a line per channel it fails to open) and ssh blocks on it, keepalives and all.
fn drain(err: Option<ChildStderr>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut tail = Vec::new();
        if let Some(mut e) = err {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = e.read(&mut buf) {
                tail.extend_from_slice(&buf[..n]);
                let over = tail.len().saturating_sub(ERR_TAIL);
                tail.drain(..over);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    })
}

struct Supervisor {
    node: Node,
    saved: bool,
    /// where `nodes.json` is: `removed` rereads it
    home: PathBuf,
    /// (mtime, size) of `nodes.json` when `removed` last read it; the size catches an edit
    /// within a coarse mtime's resolution
    seen: std::cell::Cell<Option<(std::time::SystemTime, u64)>>,
    /// a probe the caller already ran, used by the first connect
    probed: std::cell::Cell<Option<(NodeInfo, Duration)>>,
    sock: PathBuf,
    state: Arc<Mutex<NodeState>>,
    info: Arc<Mutex<Option<NodeInfo>>>,
    last_activity: Arc<AtomicU64>,
    rx: Receiver<Cmd>,
}

/// How one connection attempt ended.
enum End {
    Stop,
    Failed { state: NodeState, was_up: bool },
}

impl Supervisor {
    fn set(&self, s: NodeState) {
        *self.state.lock().unwrap() = s;
    }

    fn has_recent_activity(&self) -> bool {
        is_activity_fresh(self.last_activity.load(Ordering::Relaxed), now_ms())
    }

    /// The node was deleted from `nodes.json`; the file is parsed again only when it changed.
    fn removed(&self) -> bool {
        if !self.saved {
            return false;
        }
        let stamp = std::fs::metadata(crate::paths::nodes_file(&self.home))
            .and_then(|m| Ok((m.modified()?, m.len())))
            .ok();
        if stamp.is_some() && stamp == self.seen.get() {
            return false;
        }
        self.seen.set(stamp);
        nodes::list(&self.home).is_ok_and(|l| !l.iter().any(|n| n.id == self.node.id))
    }

    /// Waits `d` for a command; true = go on (timeout or Retry), false = stop.
    fn pause(&self, d: Duration) -> bool {
        match self.rx.recv_timeout(d) {
            Ok(Cmd::Retry) | Err(RecvTimeoutError::Timeout) => true,
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => false,
        }
    }

    fn run(self) {
        let (mut attempt, mut last_seen) = (0u32, 0u64);
        loop {
            let (state, was_up) = match self.attempt() {
                End::Stop => return,
                End::Failed { state, was_up } => (state, was_up),
            };
            if was_up {
                (attempt, last_seen) = (0, crate::time::unix_now());
            }
            if state.needs_user() {
                self.set(state);
                // no retries on our own: only "Test again" or the end
                if !matches!(self.rx.recv(), Ok(Cmd::Retry)) {
                    return;
                }
                attempt = 0;
                self.set(NodeState::Connecting);
                continue;
            }
            attempt += 1;
            let error = state.detail();
            let delay = if attempt <= FAST_TRIES {
                let d = 1u64 << (attempt - 1);
                self.set(NodeState::Reconnecting {
                    attempt,
                    retry_at: crate::time::unix_now() + d,
                    error,
                });
                d
            } else {
                self.set(NodeState::Offline { error, last_seen });
                SLOW_RETRY
            };
            if !self.pause(Duration::from_secs(delay)) {
                return;
            }
        }
    }

    fn attempt(&self) -> End {
        self.last_activity.store(0, Ordering::Relaxed);
        if answers(&self.sock) {
            return self.follow_shared();
        }
        let (info, took) = match self.probed.take() {
            Some(p) => p,
            None => {
                let t0 = Instant::now();
                match nodes::probe(&self.node.host, &mut |_, _| {}) {
                    Ok(i) => (i, t0.elapsed()),
                    Err(state) => {
                        return End::Failed {
                            state,
                            was_up: false,
                        }
                    }
                }
            }
        };
        *self.info.lock().unwrap() = Some(info.clone());
        let up_timeout = up_timeout(took);
        if let Some(dir) = self.sock.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Serialize concurrent ssh startups across processes: if a peer finishes starting
        // the tunnel while we wait, reuse its live socket instead of racing on StreamLocalBindUnlink.
        let mut start_lock = match self.acquire_start_lock() {
            Ok(guard) => guard,
            Err(end) => return end,
        };
        if answers(&self.sock) {
            drop(start_lock);
            return self.follow_shared();
        }
        let spawned = nodes::ssh()
            .args(["-N", "-o", "ExitOnForwardFailure=yes"])
            .args(["-o", "StreamLocalBindUnlink=yes"])
            .args(["-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"])
            .arg("-L")
            .arg(format!("{}:{}", self.sock.display(), info.socket))
            .args(["--", &self.node.host])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                return End::Failed {
                    state: NodeState::offline(format!("cannot run ssh: {e}")),
                    was_up: false,
                }
            }
        };
        let stderr = drain(child.stderr.take());
        let started = Instant::now();
        let (mut up, mut fails) = (false, 0u32);
        for tick in 0u64.. {
            match self.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    kill(&mut child);
                    return End::Stop;
                }
                Ok(Cmd::Retry) => {
                    kill(&mut child);
                    return End::Failed {
                        state: NodeState::offline("reconnect requested"),
                        was_up: up,
                    };
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if let Ok(Some(status)) = child.try_wait() {
                let mut err = stderr.join().unwrap_or_default();
                if err.trim().is_empty() {
                    err = format!("ssh exited: {status}");
                }
                return End::Failed {
                    state: nodes::classify(status.code(), &err),
                    was_up: up,
                };
            }
            if up && tick % HEALTH_TICKS == HEALTH_TICKS - 1 {
                if self.has_recent_activity() || answers(&self.sock) {
                    fails = 0;
                } else {
                    fails += 1;
                }
                if fails >= HEALTH_FAILS {
                    kill(&mut child);
                    return End::Failed {
                        state: NodeState::offline("the node's daemon does not answer"),
                        was_up: true,
                    };
                }
            }
            if !up {
                // the handshake, not just a bound socket: the far end must answer
                if answers(&self.sock) {
                    up = true;
                    start_lock.take();
                    self.set(NodeState::Connected);
                } else if started.elapsed() > up_timeout {
                    kill(&mut child);
                    let error = format!("the tunnel did not answer in {}s", up_timeout.as_secs());
                    return End::Failed {
                        state: NodeState::offline(error),
                        was_up: false,
                    };
                }
            }
            if tick % 5 == 4 && self.removed() {
                kill(&mut child);
                return End::Stop;
            }
        }
        unreachable!("the tick loop only ends by returning")
    }

    /// Acquires `<sock>.start.lock` before spawning `ssh`, polling so `Cmd::Stop` cancels
    /// promptly and returning early if the peer's socket comes up while we wait.
    fn acquire_start_lock(&self) -> Result<Option<std::fs::File>, End> {
        let lock_path = self.sock.with_extension("start.lock");
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
        else {
            return Ok(None);
        };
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if answers(&self.sock) {
                        return Ok(None);
                    }
                    match self.rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                            return Err(End::Stop);
                        }
                        Ok(Cmd::Retry) | Err(RecvTimeoutError::Timeout) => {}
                    }
                }
                Err(_) => return Ok(None),
            }
        }
    }

    /// Another process (the window, another CLI) already keeps this tunnel up: use it while
    /// it lasts.
    fn follow_shared(&self) -> End {
        self.set(NodeState::Connected);
        loop {
            // as often as the owner checks its daemon (`HEALTH_TICKS`); Stop/Retry wake it at once
            if !self.pause(Duration::from_secs(5)) {
                return End::Stop;
            }
            if self.removed() {
                return End::Stop;
            }
            if !self.has_recent_activity() && !answers(&self.sock) {
                return End::Failed {
                    state: NodeState::offline("the shared tunnel closed"),
                    was_up: true,
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_freshness_respects_window() {
        assert!(!is_activity_fresh(0, 100), "zero means never observed");
        assert!(is_activity_fresh(1_000, 5_000));
        assert!(is_activity_fresh(1_000, 1_000 + ACTIVITY_FRESH_MS));
        assert!(!is_activity_fresh(1_000, 1_000 + ACTIVITY_FRESH_MS + 1));
    }
}
