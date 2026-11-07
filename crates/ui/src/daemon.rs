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
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// The tunnels of the remote nodes this window holds.
static TUNNELS: Mutex<BTreeMap<NodeId, Arc<Tunnel>>> = Mutex::new(BTreeMap::new());

/// Starts holding `node`'s tunnel, or (None) drops it: its ssh ends with the last user.
pub fn set_tunnel(node: &NodeId, t: Option<Tunnel>) {
    let mut m = TUNNELS.lock().unwrap();
    match t {
        Some(t) => m.insert(node.clone(), Arc::new(t)),
        None => m.remove(node),
    };
}

/// Ends every tunnel (their ssh processes with them) before the window exits: statics are
/// not dropped at exit, and an orphaned `ssh -N` would outlive the window.
pub fn drop_tunnels() {
    let all = std::mem::take(&mut *TUNNELS.lock().unwrap());
    drop(all);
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

    /// Connects to the running daemon; does not start it.
    pub fn connect(&self) -> Result<Connection> {
        if !self.node.is_local() {
            return self.remote();
        }
        Connection::connect()
    }

    /// Connects, starting the local daemon if it is down. A node's tunnel starts its daemon
    /// on every reconnect (`node-info`), so a remote node only connects.
    pub fn connect_or_start(&self) -> Result<Connection> {
        if !self.node.is_local() {
            return self.remote();
        }
        client::connect_or_spawn()
    }

    /// Connects, starting the daemon or restarting an idle one that runs an old build.
    pub fn connect_fresh(&self) -> Result<(Connection, DaemonBuild)> {
        if !self.node.is_local() {
            return Ok((self.remote()?, DaemonBuild::Current));
        }
        protoagent_core::client::daemon::connect_fresh()
    }

    /// Restarts the daemon; running sessions resume with the same id. A node's daemon is
    /// restarted over ssh, then reached through the tunnel again.
    pub fn restart(&self) -> Result<Connection> {
        if self.node.is_local() {
            return client::restart_daemon();
        }
        let t = tunnel(&self.node).with_context(|| format!("no node {}", self.node))?;
        let host = t.host().to_string();
        let out = std::process::Command::new("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "--",
                &host,
            ])
            .arg(r#"sh -c 'PATH="$PATH:$HOME/.local/bin" exec protoagent daemon --restart'"#)
            .stdin(std::process::Stdio::null())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_node_without_a_tunnel_errors_instead_of_reaching_the_local_daemon() {
        let d = Daemon::for_node(&NodeId::new("box"));
        let e = d.connect().err().map(|e| e.to_string());
        assert_eq!(e.as_deref(), Some("node box is not in nodes.json"));
        assert!(d.connect_or_start().is_err() && d.restart().is_err() && !d.stale());
        assert!(
            !crate::data::load_home(&d, Vec::new()).stale,
            "stale is read off the UI thread"
        );
        // and typing into its panes is dropped, the local node's is not
        assert!(!reachable(&NodeId::new("box")) && reachable(&NodeId::local()));
    }
}
