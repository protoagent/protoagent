//! The one place the UI opens daemon connections. Every call site takes the [`Daemon`] of the
//! node it acts on (`Daemon::for_node(&key.node)`), clones it into `Task::perform` closures
//! and pane workers, and never reaches for the local socket itself, so a fleet node later
//! changes only this file.

use crate::NodeId;
use anyhow::{bail, Result};
use protoagent_core::client::daemon::DaemonBuild;
use protoagent_protocol::client::{self, Connection};

/// The daemon of one node. Only the local node is reachable (on `client::sock_path()`); any
/// other node answers every call with an error, so its card shows it down (M6 stage 5).
/// `Hash`: the session watch subscription is keyed by it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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

    /// Remote nodes are not implemented: only the local one resolves.
    fn local_only(&self) -> Result<()> {
        if !self.node.is_local() {
            bail!("node {}: remote nodes are not supported yet", self.node);
        }
        Ok(())
    }

    /// Connects to the running daemon; does not start it.
    pub fn connect(&self) -> Result<Connection> {
        self.local_only()?;
        Connection::connect()
    }

    /// Connects, starting the local daemon if it is down.
    pub fn connect_or_start(&self) -> Result<Connection> {
        self.local_only()?;
        client::connect_or_spawn()
    }

    /// Connects, starting the daemon or restarting an idle one that runs an old build.
    pub fn connect_fresh(&self) -> Result<(Connection, DaemonBuild)> {
        self.local_only()?;
        protoagent_core::client::daemon::connect_fresh()
    }

    /// Restarts the daemon; running sessions resume with the same id.
    pub fn restart(&self) -> Result<Connection> {
        self.local_only()?;
        client::restart_daemon()
    }

    /// The daemon runs an old build (its binary was replaced since it started).
    pub fn stale(&self) -> bool {
        self.local_only().is_ok() && client::daemon_stale()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_node_errors_instead_of_reaching_the_local_daemon() {
        let d = Daemon::for_node(&NodeId::new("box"));
        let e = d.connect().err().map(|e| e.to_string());
        assert_eq!(
            e.as_deref(),
            Some("node box: remote nodes are not supported yet")
        );
        assert!(d.connect_or_start().is_err() && d.restart().is_err() && !d.stale());
    }
}
