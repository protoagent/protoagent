//! The one place the UI opens daemon connections. Every call site holds a [`Daemon`] (from
//! `App::daemon`, cloned into `Task::perform` closures and pane workers) instead of reaching
//! for the local socket itself, so a fleet node later changes only this file.

use anyhow::Result;
use protoagent_core::client::daemon::DaemonBuild;
use protoagent_protocol::client::{self, Connection};

/// The daemon the UI talks to. Today always the local one on `client::sock_path()`.
/// `Hash`: the session watch subscription is keyed by it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Daemon;

impl Daemon {
    /// The daemon of this machine, the one the UI starts when it is down.
    pub fn local() -> Self {
        Daemon
    }

    /// Connects to the running daemon; does not start it.
    pub fn connect(&self) -> Result<Connection> {
        Connection::connect()
    }

    /// Connects, starting the local daemon if it is down.
    pub fn connect_or_start(&self) -> Result<Connection> {
        client::connect_or_spawn()
    }

    /// Connects, starting the daemon or restarting an idle one that runs an old build.
    pub fn connect_fresh(&self) -> Result<(Connection, DaemonBuild)> {
        protoagent_core::client::daemon::connect_fresh()
    }

    /// Restarts the daemon; running sessions resume with the same id.
    pub fn restart(&self) -> Result<Connection> {
        client::restart_daemon()
    }

    /// The daemon runs an old build (its binary was replaced since it started).
    pub fn stale(&self) -> bool {
        client::daemon_stale()
    }
}
