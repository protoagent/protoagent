//! The SSH tunnel to one node: `ssh -N -L <local.sock>:<remote.sock> <host>`.
//! A cold-start failure parks the node in `offline` immediately; a drop of a live tunnel waits
//! once for a brief grace retry, then parks in `offline` until the user calls [`Tunnel::retry_now`].
//! Killed when the [`Tunnel`] drops or the node leaves `nodes.json`.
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
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// After a live tunnel drops, wait this long before making one quiet automatic retry
/// (covers brief Wi-Fi blips and laptop wake-from-sleep).
const GRACE_RETRY_SECS: u64 = 3;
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

#[derive(Default)]
struct ControlState {
    stop: bool,
    retry: bool,
}

/// Coalesced, stop-prioritized control signal for a [`Tunnel`] supervisor thread.
struct Control {
    state: Mutex<ControlState>,
    cvar: Condvar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitCmd {
    Stop,
    Retry,
    Timeout,
}

impl Control {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ControlState::default()),
            cvar: Condvar::new(),
        })
    }

    fn is_stopped(&self) -> bool {
        self.state.lock().unwrap().stop
    }

    fn request_stop(&self) {
        let mut g = self.state.lock().unwrap();
        g.stop = true;
        self.cvar.notify_all();
    }

    fn request_retry(&self) {
        let mut g = self.state.lock().unwrap();
        if !g.stop {
            g.retry = true;
            self.cvar.notify_all();
        }
    }

    fn clear_retry(&self) {
        self.state.lock().unwrap().retry = false;
    }

    fn wait_timeout(&self, timeout: Duration) -> WaitCmd {
        let deadline = Instant::now() + timeout;
        let mut g = self.state.lock().unwrap();
        loop {
            if g.stop {
                return WaitCmd::Stop;
            }
            if g.retry {
                g.retry = false;
                return WaitCmd::Retry;
            }
            let now = Instant::now();
            if now >= deadline {
                return WaitCmd::Timeout;
            }
            let (ng, _) = self
                .cvar
                .wait_timeout(g, deadline.saturating_duration_since(now))
                .unwrap();
            g = ng;
        }
    }

    fn wait_blocking(&self) -> WaitCmd {
        let mut g = self.state.lock().unwrap();
        loop {
            if g.stop {
                return WaitCmd::Stop;
            }
            if g.retry {
                g.retry = false;
                return WaitCmd::Retry;
            }
            g = self.cvar.wait(g).unwrap();
        }
    }

    /// Waits up to `timeout` for a stop signal without waking on or consuming `retry`.
    fn wait_stop(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut g = self.state.lock().unwrap();
        loop {
            if g.stop {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (ng, _) = self
                .cvar
                .wait_timeout(g, deadline.saturating_duration_since(now))
                .unwrap();
            g = ng;
        }
    }
}

pub struct Tunnel {
    id: String,
    host: String,
    sock: PathBuf,
    state: Arc<Mutex<NodeState>>,
    info: Arc<Mutex<Option<NodeInfo>>>,
    last_activity: Arc<AtomicU64>,
    ctrl: Arc<Control>,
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
        let ctrl = Control::new();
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
            ctrl: ctrl.clone(),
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
            ctrl,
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

    /// Signals the supervisor to stop promptly without waiting to drop the last `Arc`.
    pub fn stop(&self) {
        self.ctrl.request_stop();
    }

    /// "Retry now" / "Test again": skip the backoff, or retry a state that waits for the user.
    pub fn retry_now(&self) {
        self.ctrl.request_retry();
    }

    /// Waits for [`NodeState::Connected`]; a parked state (needs user or offline) ends the wait at once.
    pub fn wait_connected(&self, timeout: Duration) -> Result<(), NodeState> {
        let deadline = Instant::now() + timeout;
        loop {
            let st = self.state();
            if st == NodeState::Connected {
                return Ok(());
            }
            if st.is_parked() || Instant::now() >= deadline {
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
        self.ctrl.request_stop();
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
    ctrl: Arc<Control>,
}

/// How one connection attempt ended.
enum End {
    Stop,
    Retry { was_up: bool },
    Failed { state: NodeState, was_up: bool },
}

#[derive(Debug, PartialEq, Eq)]
enum FailureAction {
    Park(NodeState),
    GraceRetry(NodeState),
}

/// Pure supervisor transition after a connection attempt fails:
/// - states needing user repair park immediately;
/// - the first drop of a live tunnel schedules one quiet grace retry;
/// - a cold-start failure or a failed grace retry (`was_up == false`) parks in `Offline`.
fn next_after_failure(state: NodeState, was_up: bool, last_seen: u64, now: u64) -> FailureAction {
    if state.needs_user() {
        return FailureAction::Park(state);
    }
    if was_up {
        return FailureAction::GraceRetry(NodeState::Reconnecting {
            attempt: 1,
            retry_at: now + GRACE_RETRY_SECS,
            error: state.detail(),
        });
    }
    FailureAction::Park(NodeState::Offline {
        error: state.detail(),
        last_seen,
    })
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

    fn run(self) {
        let mut last_seen = 0u64;
        loop {
            let (state, was_up) = match self.attempt() {
                End::Stop => return,
                End::Retry { was_up } => {
                    if was_up {
                        last_seen = crate::time::unix_now();
                    }
                    self.set(NodeState::Connecting);
                    continue;
                }
                End::Failed { state, was_up } => (state, was_up),
            };
            let now = crate::time::unix_now();
            if was_up {
                last_seen = now;
            }
            match next_after_failure(state, was_up, last_seen, now) {
                FailureAction::Park(parked) => {
                    self.set(parked);
                    // No retries on our own: only manual Connect / Test again or stop.
                    if !matches!(self.ctrl.wait_blocking(), WaitCmd::Retry) {
                        return;
                    }
                    self.set(NodeState::Connecting);
                }
                FailureAction::GraceRetry(reconnecting) => {
                    self.set(reconnecting);
                    match self
                        .ctrl
                        .wait_timeout(Duration::from_secs(GRACE_RETRY_SECS))
                    {
                        WaitCmd::Stop => return,
                        WaitCmd::Retry | WaitCmd::Timeout => {
                            // Leave Reconnecting before starting the probe so the UI does not sit at 0s.
                            self.set(NodeState::Connecting);
                        }
                    }
                }
            }
        }
    }

    fn attempt(&self) -> End {
        self.last_activity.store(0, Ordering::Relaxed);
        self.ctrl.clear_retry();
        if self.ctrl.is_stopped() {
            return End::Stop;
        }
        if answers(&self.sock) {
            if self.ctrl.is_stopped() {
                return End::Stop;
            }
            return self.follow_shared();
        }
        if self.ctrl.is_stopped() {
            return End::Stop;
        }
        let (info, took) = match self.probed.take() {
            Some(p) => p,
            None => {
                let t0 = Instant::now();
                match nodes::probe_cancellable(&self.node.host, &mut |_, _| {}, &mut |d| {
                    self.ctrl.wait_stop(d)
                }) {
                    Ok(i) => (i, t0.elapsed()),
                    Err(state) => {
                        if self.ctrl.is_stopped() {
                            return End::Stop;
                        }
                        return End::Failed {
                            state,
                            was_up: false,
                        };
                    }
                }
            }
        };
        if self.ctrl.is_stopped() {
            return End::Stop;
        }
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
        if self.ctrl.is_stopped() {
            return End::Stop;
        }
        if answers(&self.sock) {
            drop(start_lock);
            return self.follow_shared();
        }
        if self.ctrl.is_stopped() {
            return End::Stop;
        }
        let spawned = nodes::ssh()
            .args(["-N", "-o", "ExitOnForwardFailure=yes"])
            .args(["-o", "StreamLocalBindUnlink=yes"])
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
            match self.ctrl.wait_timeout(Duration::from_millis(200)) {
                WaitCmd::Stop => {
                    kill(&mut child);
                    return End::Stop;
                }
                WaitCmd::Retry => {
                    kill(&mut child);
                    return End::Retry { was_up: up };
                }
                WaitCmd::Timeout => {}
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
                if self.ctrl.is_stopped() {
                    kill(&mut child);
                    return End::Stop;
                }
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
                if self.ctrl.is_stopped() {
                    kill(&mut child);
                    return End::Stop;
                }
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

    /// Acquires `<sock>.start.lock` before spawning `ssh`, polling so `stop` cancels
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
                    if self.ctrl.is_stopped() {
                        return Err(End::Stop);
                    }
                    if answers(&self.sock) {
                        return Ok(None);
                    }
                    if self.ctrl.wait_stop(Duration::from_millis(100)) {
                        return Err(End::Stop);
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
            match self.ctrl.wait_timeout(Duration::from_secs(5)) {
                WaitCmd::Stop => return End::Stop,
                WaitCmd::Retry => return End::Retry { was_up: true },
                WaitCmd::Timeout => {}
            }
            if self.removed() || self.ctrl.is_stopped() {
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

    #[test]
    fn control_stop_preempts_queued_retries() {
        let ctrl = Control::new();
        for _ in 0..100 {
            ctrl.request_retry();
        }
        ctrl.request_stop();
        assert_eq!(ctrl.wait_timeout(Duration::from_secs(1)), WaitCmd::Stop);
        assert_eq!(ctrl.wait_blocking(), WaitCmd::Stop);
    }

    #[test]
    fn control_coalesces_multiple_retries() {
        let ctrl = Control::new();
        for _ in 0..50 {
            ctrl.request_retry();
        }
        assert_eq!(ctrl.wait_timeout(Duration::from_millis(50)), WaitCmd::Retry);
        assert_eq!(
            ctrl.wait_timeout(Duration::from_millis(10)),
            WaitCmd::Timeout
        );
    }

    #[test]
    fn control_wait_stop_ignores_retry_and_wakes_on_stop() {
        let ctrl = Control::new();
        ctrl.request_retry();
        assert!(!ctrl.wait_stop(Duration::from_millis(20)));
        let c2 = ctrl.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            c2.request_stop();
        });
        let t0 = Instant::now();
        assert!(ctrl.wait_stop(Duration::from_secs(5)));
        assert!(t0.elapsed() < Duration::from_millis(500));
        let _ = t.join();
    }

    #[test]
    fn cold_start_parks_offline() {
        assert_eq!(
            next_after_failure(NodeState::offline("No route to host"), false, 0, 100),
            FailureAction::Park(NodeState::Offline {
                error: "No route to host".into(),
                last_seen: 0,
            })
        );
    }

    #[test]
    fn live_drop_schedules_grace_retry() {
        assert_eq!(
            next_after_failure(NodeState::offline("broken pipe"), true, 100, 100),
            FailureAction::GraceRetry(NodeState::Reconnecting {
                attempt: 1,
                retry_at: 100 + GRACE_RETRY_SECS,
                error: "broken pipe".into(),
            })
        );
    }

    #[test]
    fn failed_grace_retry_parks_offline_preserving_last_seen() {
        assert_eq!(
            next_after_failure(NodeState::offline("timeout"), false, 100, 105),
            FailureAction::Park(NodeState::Offline {
                error: "timeout".into(),
                last_seen: 100,
            })
        );
    }

    #[test]
    fn needs_user_parks_without_grace_retry() {
        let auth = NodeState::AuthFailed {
            error: "Permission denied".into(),
        };
        assert_eq!(
            next_after_failure(auth.clone(), true, 100, 100),
            FailureAction::Park(auth)
        );
    }
}
