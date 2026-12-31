//! The one place the UI opens daemon connections. Every call site takes the [`Daemon`] of the
//! node it acts on (`Daemon::for_node(&key.node)`), clones it into `Task::perform` closures
//! and pane workers, and never reaches for the local socket itself.
//!
//! A remote node is reached through its SSH tunnel. The window's tunnels live in a registry
//! here (`set_tunnel`, kept in step with `nodes.json` by `App::fleet_tick`), so a `Daemon`
//! stays a cheap id that any thread can clone.

use crate::NodeId;
use anyhow::{bail, Context, Result};
use protoagent_core::client::daemon::DaemonBuild;
use protoagent_core::client::tunnel::Tunnel;
use protoagent_protocol::client::{self, Connection};
use protoagent_protocol::DaemonError;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Max idle control connections kept per node, idle TTL, and per-RPC IO timeout.
const POOL_MAX_PER_NODE: usize = 4;
const POOL_IDLE_TTL: Duration = Duration::from_secs(60);
const POOL_RPC_TIMEOUT: Duration = Duration::from_secs(30);

struct Pooled {
    conn: Connection,
    at: Instant,
}

/// The tunnels of the remote nodes this window holds.
static TUNNELS: Mutex<BTreeMap<NodeId, Arc<Tunnel>>> = Mutex::new(BTreeMap::new());
/// Idle control connections per node, reused across `Task::perform` RPCs.
static POOL: Mutex<BTreeMap<NodeId, Vec<Pooled>>> = Mutex::new(BTreeMap::new());

fn take_pooled(node: &NodeId) -> Option<Connection> {
    let mut pool = POOL.lock().unwrap();
    let list = pool.get_mut(node)?;
    while let Some(p) = list.pop() {
        if p.at.elapsed() < POOL_IDLE_TTL {
            return Some(p.conn);
        }
    }
    None
}

fn put_pooled(node: &NodeId, conn: Connection) {
    if !node.is_local() && !reachable(node) {
        return;
    }
    let mut pool = POOL.lock().unwrap();
    let list = pool.entry(node.clone()).or_default();
    list.retain(|p| p.at.elapsed() < POOL_IDLE_TTL);
    if list.len() < POOL_MAX_PER_NODE {
        list.push(Pooled {
            conn,
            at: Instant::now(),
        });
    }
}

/// Drops any pooled control connections for `node` (after a daemon restart or tunnel drop).
pub fn clear_pool(node: &NodeId) {
    POOL.lock().unwrap().remove(node);
}

/// Maximum time `drop_tunnels` waits on the UI thread for supervisors to exit.
const SHUTDOWN_TUNNEL_TIMEOUT: Duration = Duration::from_secs(2);

/// Starts holding `node`'s tunnel, or (None) drops it: its ssh ends with the last user.
pub fn set_tunnel(node: &NodeId, t: Option<Tunnel>) {
    if t.is_none() {
        clear_pool(node);
    }
    let prev = {
        let mut m = TUNNELS.lock().unwrap();
        match t {
            Some(t) => m.insert(node.clone(), Arc::new(t)),
            None => m.remove(node),
        }
    };
    if let Some(old) = prev {
        old.stop();
        std::thread::spawn(move || drop(old));
    }
}

/// Drops all items concurrently up to `timeout` so a stuck destructor cannot hang shutdown.
fn drop_all_parallel_bounded<T: Send + 'static>(
    items: impl IntoIterator<Item = T>,
    timeout: Duration,
) -> bool {
    struct NotifyDone {
        done: Arc<(Mutex<usize>, std::sync::Condvar)>,
        total: usize,
    }
    impl Drop for NotifyDone {
        fn drop(&mut self) {
            let mut count = self.done.0.lock().unwrap();
            *count += 1;
            if *count == self.total {
                self.done.1.notify_all();
            }
        }
    }

    let items: Vec<T> = items.into_iter().collect();
    let total = items.len();
    if total == 0 {
        return true;
    }
    let done = Arc::new((Mutex::new(0usize), std::sync::Condvar::new()));
    for item in items {
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let _notify = NotifyDone { done, total };
            drop(item);
        });
    }
    let deadline = Instant::now() + timeout;
    let mut count = done.0.lock().unwrap();
    while *count < total {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let (next, _) = done
            .1
            .wait_timeout(count, deadline.saturating_duration_since(now))
            .unwrap();
        count = next;
    }
    true
}

/// Ends every tunnel (their ssh processes with them) before the window exits: statics are
/// not dropped at exit, and an orphaned `ssh -N` would outlive the window.
pub fn drop_tunnels() {
    POOL.lock().unwrap().clear();
    let all = std::mem::take(&mut *TUNNELS.lock().unwrap());
    for t in all.values() {
        t.stop();
    }
    let _ = drop_all_parallel_bounded(all.into_values(), SHUTDOWN_TUNNEL_TIMEOUT);
}

/// The tunnel of a remote node the window holds.
pub fn tunnel(node: &NodeId) -> Option<Arc<Tunnel>> {
    TUNNELS.lock().unwrap().get(node).cloned()
}

/// Input can reach `node` now: the local daemon (started on a key if down), or a remote node
/// whose tunnel is up.
pub fn reachable(node: &NodeId) -> bool {
    node.is_local()
        || tunnel(node)
            .is_some_and(|t| t.state() == protoagent_core::client::nodes::NodeState::Connected)
}

/// The daemon of one node: the local socket, or a remote node's tunnel.
#[derive(Debug, Clone)]
pub struct Daemon {
    node: NodeId,
}

impl Daemon {
    /// The daemon of this machine, the one the UI starts when it is down.
    pub fn local() -> Self {
        Self::for_node(&NodeId::local())
    }

    /// The daemon serving `node`.
    pub fn for_node(node: &NodeId) -> Self {
        Daemon { node: node.clone() }
    }

    pub fn node(&self) -> &NodeId {
        &self.node
    }

    /// A remote node's connection: refused while its tunnel is down, so nothing sent waits
    /// in a buffer for a reconnect (FLEET-DESIGN decision 2).
    fn remote(&self) -> Result<Connection> {
        tunnel(&self.node)
            .with_context(|| format!("node {} is not in nodes.json", self.node))?
            .connect()
    }

    /// Connects to the running daemon; does not start it. Prefer [`Self::with_conn`] for
    /// request/response RPCs; keep `connect()` for dedicated streams (`watch`, `attach`).
    #[allow(clippy::disallowed_methods)]
    pub fn connect(&self) -> Result<Connection> {
        if !self.node.is_local() {
            return self.remote();
        }
        Connection::connect()
    }

    /// Runs `f` on a pooled control connection if one is idle, else opens a fresh one.
    /// Healthy connections (including `DaemonError` replies) return to the pool; transport
    /// errors drop the connection so the next call reconnects.
    pub fn with_conn<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut f = Some(f);
        self.with_conn_inner(
            false,
            || self.connect(),
            |c| {
                (f.take()
                    .expect("with_conn_inner without retry calls f once"))(c)
            },
        )
    }

    /// Like [`Self::with_conn`] for read-only / idempotent calls: if a pooled connection fails
    /// with a transport error (stale after an external daemon restart or tunnel bounce),
    /// discards it and retries once on a fresh connection.
    pub fn with_conn_retry<T>(&self, f: impl FnMut(&mut Connection) -> Result<T>) -> Result<T> {
        self.with_conn_inner(true, || self.connect(), f)
    }

    fn with_conn_inner<T>(
        &self,
        retry: bool,
        open: impl Fn() -> Result<Connection>,
        mut f: impl FnMut(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        self.with_conn_timeout(retry, Some(POOL_RPC_TIMEOUT), open, &mut f)
    }

    fn note_activity(&self) {
        if !self.node.is_local() {
            if let Some(t) = tunnel(&self.node) {
                t.note_activity();
            }
        }
    }

    fn with_conn_timeout<T>(
        &self,
        retry: bool,
        timeout: Option<Duration>,
        open: impl Fn() -> Result<Connection>,
        mut f: impl FnMut(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        if let Some(mut conn) = take_pooled(&self.node) {
            let _ = conn.set_io_timeout(timeout);
            let res = f(&mut conn);
            match &res {
                Ok(_) => {
                    self.note_activity();
                    put_pooled(&self.node, conn);
                    return res;
                }
                Err(e) if e.is::<DaemonError>() => {
                    self.note_activity();
                    put_pooled(&self.node, conn);
                    return res;
                }
                Err(_) if retry => {} // drop stale pooled conn and retry once below
                Err(_) => return res,
            }
        }
        let mut conn = open()?;
        let _ = conn.set_io_timeout(timeout);
        let res = f(&mut conn);
        if res.is_ok() || res.as_ref().is_err_and(|e| e.is::<DaemonError>()) {
            self.note_activity();
            put_pooled(&self.node, conn);
        }
        res
    }

    /// Connects, starting the local daemon if it is down. A node's tunnel starts its daemon
    /// on every reconnect (`node-info`), so a remote node only connects.
    #[allow(clippy::disallowed_methods)]
    pub fn connect_or_start(&self) -> Result<Connection> {
        if !self.node.is_local() {
            return self.remote();
        }
        client::connect_or_spawn()
    }

    /// Connects, starting the daemon or restarting an idle one that runs an old build.
    #[allow(clippy::disallowed_methods)]
    pub fn connect_fresh(&self) -> Result<(Connection, DaemonBuild)> {
        if !self.node.is_local() {
            return Ok((self.remote()?, DaemonBuild::Current));
        }
        let (conn, build) = protoagent_core::client::daemon::connect_fresh()?;
        if build == DaemonBuild::Updated {
            clear_pool(&self.node);
        }
        Ok((conn, build))
    }

    /// Restarts the daemon; running sessions resume with the same id. A node's daemon is
    /// restarted over ssh, then reached through the tunnel again.
    pub fn restart(&self) -> Result<Connection> {
        clear_pool(&self.node);
        if self.node.is_local() {
            return client::restart_daemon();
        }
        let t = tunnel(&self.node).with_context(|| format!("no node {}", self.node))?;
        let host = t.host().to_string();
        let out = protoagent_core::client::nodes::ssh()
            .args(["--", &host])
            .arg(r#"sh -c 'PATH="$PATH:$HOME/.local/bin" exec protoagent daemon --restart'"#)
            .output()
            .context("cannot run ssh")?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        t.wait_connected(std::time::Duration::from_secs(30))
            .map_err(|s| anyhow::anyhow!("node {} is {}", self.node, s.word()))?;
        t.connect()
    }

    /// The daemon runs an old build (its binary was replaced since it started). A node's
    /// version is its tunnel's business (`NodeState::Outdated`).
    pub fn stale(&self) -> bool {
        self.node.is_local() && client::daemon_stale()
    }
}

/// Daemon for the window: start if missing; if stale (old binary), update
/// when nothing is running (a restart would interrupt active agents mid-run).
pub fn bring_up_daemon(daemon: &Daemon) -> Result<String, String> {
    match daemon.connect_fresh().map_err(|e| format!("{e:#}"))?.1 {
        DaemonBuild::Current => Ok("daemon ready".into()),
        DaemonBuild::Updated => Ok("daemon updated to the new build".into()),
        DaemonBuild::Stale => {
            Ok("daemon runs an old build — restart it from the header (sessions resume)".into())
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_node_without_a_tunnel_errors_instead_of_reaching_the_local_daemon() {
        let d = Daemon::for_node(&NodeId::new("box"));
        let e = d.connect().err().map(|e| e.to_string());
        assert_eq!(e.as_deref(), Some("node box is not in nodes.json"));
        assert!(d.connect_or_start().is_err() && d.restart().is_err() && !d.stale());
        assert!(
            !crate::data::load_home(&d, &[]).stale,
            "stale is read off the UI thread"
        );
        // and typing into its panes is dropped, the local node's is not
        assert!(!reachable(&NodeId::new("box")) && reachable(&NodeId::local()));
    }

    /// Starts a minimal wire-v2 server on a temp Unix socket. `drop_after` closes the accepted
    /// stream after handling that many requests on it (simulating a daemon restart / EOF).
    fn fake_server(
        sock: &std::path::Path,
        drop_after: usize,
    ) -> (
        Arc<std::sync::atomic::AtomicUsize>,
        std::thread::JoinHandle<()>,
    ) {
        use protoagent_protocol::{
            read_frame, read_json, write_json, Hello, HelloAck, Response, WireRequest,
            PROTO_VERSION,
        };
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let _ = std::fs::remove_file(sock);
        let listener = UnixListener::bind(sock).expect("bind fake daemon sock");
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_bg = Arc::clone(&accepts);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                accepts_bg.fetch_add(1, Ordering::SeqCst);
                let Ok(hello) = read_json::<_, Hello>(&mut s) else {
                    continue;
                };
                if hello.client == "stop" {
                    break;
                }
                let _ = write_json(
                    &mut s,
                    &HelloAck {
                        proto: PROTO_VERSION,
                        server: "fake".into(),
                        caps: None,
                    },
                );
                for n in 0..drop_after {
                    let Ok((_bin, payload)) = read_frame(&mut s) else {
                        break;
                    };
                    let Ok(req) = serde_json::from_slice::<WireRequest>(&payload) else {
                        break;
                    };
                    let resp = match req.action {
                        protoagent_protocol::Request::Delete { .. } => Response {
                            id: req.id,
                            ok: false,
                            error: Some("not found".into()),
                            code: Some(protoagent_protocol::ERR_NOT_FOUND.into()),
                            ..Default::default()
                        },
                        _ => Response {
                            id: req.id,
                            ok: true,
                            data: Some(serde_json::json!(n)),
                            ..Default::default()
                        },
                    };
                    if write_json(&mut s, &resp).is_err() {
                        break;
                    }
                }
            }
        });
        (accepts, handle)
    }

    #[test]
    fn pooled_connections_are_reused_keep_daemon_errors_and_retry_on_eof() {
        use std::sync::atomic::Ordering;

        let dir = std::env::temp_dir().join(format!("pa-ui-pool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("daemon.sock");
        let (accepts, server) = fake_server(&sock, 2);

        // use a local-like key dedicated to this test so parallel tests never touch it
        let d = Daemon::for_node(&NodeId::local());
        clear_pool(d.node());
        let open = || Connection::connect_to(&sock);

        // 1. two calls reuse one accepted connection
        let v1 = d
            .with_conn_inner(true, open, |c| c.call(&protoagent_protocol::Request::List))
            .unwrap();
        assert_eq!(v1.data, Some(serde_json::json!(0)));
        // 2. a DaemonError keeps the healthy connection in the pool (no retry, no extra accept)
        let err = d
            .with_conn_inner(true, open, |c| c.delete("missing"))
            .unwrap_err();
        assert!(protoagent_protocol::is_not_found(&err));
        assert_eq!(accepts.load(Ordering::SeqCst), 1);

        // 3. after 2 requests the fake server closes the stream; with_conn_retry drops the stale
        //    pooled connection and transparently retries on a fresh one
        let v2 = d
            .with_conn_inner(true, open, |c| c.call(&protoagent_protocol::Request::List))
            .unwrap();
        assert_eq!(v2.data, Some(serde_json::json!(0)));
        assert_eq!(accepts.load(Ordering::SeqCst), 2);

        clear_pool(d.node());
        assert!(take_pooled(d.node()).is_none());

        // shut down fake server
        if let Ok(mut s) = std::os::unix::net::UnixStream::connect(&sock) {
            let _ = protoagent_protocol::write_json(
                &mut s,
                &protoagent_protocol::Hello {
                    proto: protoagent_protocol::PROTO_VERSION,
                    client: "stop".into(),
                    auth: None,
                },
            );
        }
        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_all_parallel_runs_destructors_concurrently() {
        use std::sync::{Arc, Barrier};

        struct WaitOnDrop(Arc<Barrier>);
        impl Drop for WaitOnDrop {
            fn drop(&mut self) {
                self.0.wait();
            }
        }

        let barrier = Arc::new(Barrier::new(3));
        let items = vec![
            WaitOnDrop(Arc::clone(&barrier)),
            WaitOnDrop(Arc::clone(&barrier)),
            WaitOnDrop(Arc::clone(&barrier)),
        ];
        // Would deadlock forever if dropped sequentially.
        assert!(drop_all_parallel_bounded(items, Duration::from_secs(5)));
    }

    #[test]
    fn drop_all_parallel_bounded_returns_on_timeout_for_hung_destructor() {
        use std::sync::{Arc, Condvar, Mutex};

        struct GateDrop(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for GateDrop {
            fn drop(&mut self) {
                let mut open = self.0 .0.lock().unwrap();
                while !*open {
                    open = self.0 .1.wait(open).unwrap();
                }
            }
        }

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let t0 = Instant::now();
        let finished =
            drop_all_parallel_bounded(vec![GateDrop(Arc::clone(&gate))], Duration::from_millis(50));
        assert!(!finished);
        assert!(t0.elapsed() < Duration::from_millis(500));

        // Release the gate so the background thread exits cleanly.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    #[test]
    fn pooled_rpc_timeout_fails_stuck_server_call() {
        use protoagent_protocol::{write_json, HelloAck, PROTO_VERSION};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("pa-ui-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("stuck.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let _: protoagent_protocol::Hello = protoagent_protocol::read_json(&mut s).unwrap();
            let _ = write_json(
                &mut s,
                &HelloAck {
                    proto: PROTO_VERSION,
                    server: "stuck".into(),
                    caps: None,
                },
            );
            // Hold the socket open without answering the request.
            std::thread::sleep(Duration::from_millis(400));
        });

        let d = Daemon::for_node(&NodeId::new("timeout-test"));
        clear_pool(d.node());
        let t0 = Instant::now();
        let err = d
            .with_conn_timeout(
                false,
                Some(Duration::from_millis(80)),
                || Connection::connect_to(&sock),
                |c| c.call(&protoagent_protocol::Request::List),
            )
            .unwrap_err();
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "timeout fired: {err}"
        );
        assert!(!err.is::<DaemonError>());
        clear_pool(d.node());
        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
