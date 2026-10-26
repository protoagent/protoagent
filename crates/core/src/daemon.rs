//! Client-side rules shared by the window and the CLI: connecting to a current daemon and
//! opening an assignment. They were written twice, once in each client, and drifted.

use crate::store::{Assignment, Store};
use anyhow::Result;
use protoagent_protocol::client::{self, Connection};
use protoagent_protocol::Status;

/// Claude without permission prompts — the default for new claude assignments in both clients.
pub const SKIP_PERMISSIONS: &str = "--dangerously-skip-permissions";

/// The daemon build `connect_fresh` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonBuild {
    Current,
    /// it ran an old build and nobody was working — restarted on the new one
    Updated,
    /// old build, but agents are running: a restart would cut them off mid-reply
    Stale,
}

/// Connects (starting the daemon if needed). A daemon on an old build is restarted only when
/// no session runs; if the list cannot be read, it counts as busy.
pub fn connect_fresh() -> Result<(Connection, DaemonBuild)> {
    let mut conn = client::connect_or_spawn()?;
    if !client::daemon_stale() {
        return Ok((conn, DaemonBuild::Current));
    }
    let busy = conn
        .list()
        .map(|l| l.iter().any(|i| i.status == Status::Running))
        .unwrap_or(true);
    if busy {
        return Ok((conn, DaemonBuild::Stale));
    }
    Ok((client::restart_daemon()?, DaemonBuild::Updated))
}

/// Starts (or reuses) the assignment's session and records what the daemon reports: the agent
/// session id if it was unknown, the time it was opened, status running.
pub fn open_assignment(conn: &mut Connection, store: &Store, key: &str) -> Result<Assignment> {
    let mut a = store.get(key)?;
    let info = conn.ensure(
        &a.id,
        &a.agent,
        &a.workdir,
        Some(a.agent_session_id.clone()),
    )?;
    if a.agent_session_id.is_empty() && !info.agent_session_id.is_empty() {
        a.agent_session_id = info.agent_session_id;
    }
    a.last_opened_at = protoagent_protocol::now_rfc3339();
    a.status = "running".into();
    store.save(&a)?;
    Ok(a)
}
