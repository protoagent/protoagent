//! Client-side rules shared by the window and the CLI: connecting to a current daemon and
//! opening an assignment. They were written twice, once in each client, and drifted.
//!
//! ```no_run
//! use protoagent_core::client::daemon::{self, DaemonBuild};
//! use protoagent_protocol::NewAssignment;
//!
//! let (mut conn, build) = daemon::connect_fresh()?;
//! if build == DaemonBuild::Stale {
//!     eprintln!("daemon runs an old build; restart it when the agents are idle");
//! }
//! let spec = NewAssignment { name: "fix tests".into(), agent: "claude".into(), ..Default::default() };
//! let a = daemon::new_assignment(&mut conn, "/path/to/project", spec, true, None)?;
//! # let _ = a;
//! # Ok::<(), anyhow::Error>(())
//! ```

use crate::project::{ProjectSnapshot, ProjectSummary};
use crate::store::Assignment;
use anyhow::Result;
use protoagent_protocol::client::{self, Connection};
use protoagent_protocol::{AssignmentPatch, NewAssignment, Request, Status};

/// Claude without permission prompts — the default for new claude assignments in both clients.
pub const SKIP_PERMISSIONS: &str = "--dangerously-skip-permissions";

/// The daemon build [`connect_fresh`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonBuild {
    /// the daemon runs the installed binary
    Current,
    /// it ran an old build and nobody was working — restarted on the new one
    Updated,
    /// old build, but agents are running: a restart would cut them off mid-reply
    Stale,
}

/// Connects (starting the daemon if needed). A daemon on an old build is restarted only when
/// no session runs; if the list cannot be read, it counts as busy.
///
/// ```no_run
/// let (mut conn, _build) = protoagent_core::client::daemon::connect_fresh()?;
/// println!("{} sessions", conn.list()?.len());
/// # Ok::<(), anyhow::Error>(())
/// ```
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

/// Sends `req` and parses the reply's data. The daemon is the only writer of assignment files:
/// the assignment requests below return the assignment as written.
fn call_as<T: serde::de::DeserializeOwned>(conn: &mut Connection, req: &Request) -> Result<T> {
    conn.call_as_or_null(req)
}

/// Load of the daemon's machine; the first call takes ~1 s (CPU is measured over it).
pub fn machine(conn: &mut Connection) -> Result<protoagent_protocol::Machine> {
    call_as(conn, &Request::Machine)
}

/// General and the recent projects with their assignments, read by the daemon.
pub fn projects(conn: &mut Connection) -> Result<Vec<ProjectSummary>> {
    call_as(conn, &Request::Projects)
}

/// One project read by the daemon; `open` also moves it to the top of the recents;
/// `summarize` lets the node make the due session summaries.
pub fn project(
    conn: &mut Connection,
    workdir: &str,
    open: bool,
    summarize: bool,
) -> Result<ProjectSnapshot> {
    call_as(
        conn,
        &Request::Project {
            workdir: workdir.into(),
            open,
            summarize,
        },
    )
}

/// The assignments of one project, read by the daemon; see `Request::Assignments`. A daemon
/// older than that request (a remote node not updated yet) is asked for the whole project.
pub fn assignments(conn: &mut Connection, workdir: &str) -> Result<Vec<crate::store::Assignment>> {
    if conn.lacks(protoagent_protocol::cap::ASSIGNMENTS) {
        return Ok(project(conn, workdir, false, false)?.assignments);
    }
    let req = Request::Assignments {
        workdir: workdir.into(),
    };
    match call_as(conn, &req) {
        Err(e) if protoagent_protocol::is_unknown_request(&e) => {
            Ok(project(conn, workdir, false, false)?.assignments)
        }
        r => r,
    }
}

/// GitHub status computed by the node with its own token; see `Request::Github`.
pub fn github(
    conn: &mut Connection,
    urls: Vec<String>,
    heads: Vec<protoagent_protocol::GithubHead>,
    focused: bool,
) -> Result<crate::github::View> {
    call_as(
        conn,
        &Request::Github {
            urls,
            heads,
            focused,
        },
    )
}

/// Linear issue status computed by the node; see `Request::Linear`. A daemon older than that
/// request answers with no entries: the links stay plain.
pub fn linear(
    conn: &mut Connection,
    items: Vec<protoagent_protocol::LinearItem>,
) -> Result<crate::linear::View> {
    if conn.lacks(protoagent_protocol::cap::LINEAR) {
        return Ok(Default::default());
    }
    match call_as(conn, &Request::Linear { items }) {
        Err(e) if protoagent_protocol::is_unknown_request(&e) => Ok(Default::default()),
        r => r,
    }
}

/// Returns installed CLI agent binaries and user-level (`~`) agent configs on the node.
/// Returns `Ok(None)` when the node's daemon predates `cap::NODE_CONFIG`.
pub fn node_config(
    conn: &mut Connection,
    refresh: bool,
) -> Result<Option<crate::project_config::NodeAgentConfig>> {
    if conn.lacks(protoagent_protocol::cap::NODE_CONFIG) {
        return Ok(None);
    }
    match call_as(conn, &Request::NodeConfig { refresh }) {
        Err(e) if protoagent_protocol::is_unknown_request(&e) => Ok(None),
        Ok(cfg) => Ok(Some(cfg)),
        Err(e) => Err(e),
    }
}

/// Atomically sets (`Some`) or clears (`None`) a single key in `<workdir>/.env.proto` on the node.
/// Secret values are write-only and never returned or logged.
pub fn set_project_secret(
    conn: &mut Connection,
    workdir: &str,
    key: &str,
    value: Option<&str>,
) -> Result<Vec<crate::project_config::IntegrationStatus>> {
    if conn.lacks(protoagent_protocol::cap::PROJECT_SECRETS) {
        anyhow::bail!("daemon on this node needs an update to edit .env.proto secrets");
    }
    let req = Request::SetProjectSecret {
        workdir: workdir.into(),
        key: key.into(),
        value: value.map(str::to_string),
    };
    match call_as(conn, &req) {
        Err(e) if protoagent_protocol::is_unknown_request(&e) => {
            anyhow::bail!("daemon on this node does not support set_project_secret yet")
        }
        r => r,
    }
}

/// The PR's merge / CI details, read fresh by the node.
pub fn github_pr(conn: &mut Connection, url: &str) -> Result<crate::github::PrDetail> {
    call_as(conn, &Request::GithubPr { url: url.into() })
}

/// Merges with the node's token, pinned to the confirmed `head_oid`. Irreversible.
pub fn github_merge(conn: &mut Connection, url: &str, head_oid: &str) -> Result<()> {
    conn.call(&Request::GithubMerge {
        url: url.into(),
        head_oid: head_oid.into(),
    })?;
    Ok(())
}

/// The failed CI job of the PR and its log tail, fetched by the node.
pub fn github_ci_log(conn: &mut Connection, url: &str, lines: u32) -> Result<crate::github::CiLog> {
    call_as(
        conn,
        &Request::GithubCiLog {
            url: url.into(),
            lines,
        },
    )
}

/// Full PR overview for the built-in PR Viewer, fetched by the node.
pub fn github_pr_overview(conn: &mut Connection, url: &str) -> Result<crate::github::PrOverview> {
    if conn.lacks(protoagent_protocol::cap::PR_VIEWER) {
        anyhow::bail!("daemon on this node needs an update for the built-in PR viewer");
    }
    call_as(conn, &Request::GithubPrOverview { url: url.into() })
}

/// Unified diff of a single file in a PR (local git fast-path or GitHub REST fallback).
#[allow(clippy::too_many_arguments)]
pub fn github_pr_file_diff(
    conn: &mut Connection,
    url: &str,
    path: &str,
    base_oid: &str,
    head_oid: &str,
    workdir: &str,
    ignore_ws: bool,
    context: u32,
) -> Result<crate::github::PrFileDiff> {
    if conn.lacks(protoagent_protocol::cap::PR_VIEWER) {
        anyhow::bail!("daemon on this node needs an update for the built-in PR viewer");
    }
    call_as(
        conn,
        &Request::GithubPrFileDiff {
            url: url.into(),
            path: path.into(),
            base_oid: base_oid.into(),
            head_oid: head_oid.into(),
            workdir: workdir.into(),
            ignore_ws,
            context,
        },
    )
}

/// Before/after raw image bytes (base64) for an image file in a PR from local git.
pub fn github_pr_image_diff(
    conn: &mut Connection,
    path: &str,
    base_oid: &str,
    head_oid: &str,
    workdir: &str,
) -> Result<crate::github::PrImageDiff> {
    if conn.lacks(protoagent_protocol::cap::PR_VIEWER) {
        anyhow::bail!("daemon on this node needs an update for the built-in PR viewer");
    }
    call_as(
        conn,
        &Request::GithubPrImageDiff {
            path: path.into(),
            base_oid: base_oid.into(),
            head_oid: head_oid.into(),
            workdir: workdir.into(),
        },
    )
}

/// Safe log tail of a specific Actions job, fetched by the node.
pub fn github_job_log(
    conn: &mut Connection,
    url: &str,
    job_id: u64,
    lines: u32,
) -> Result<crate::github::CiLog> {
    if conn.lacks(protoagent_protocol::cap::PR_VIEWER) {
        anyhow::bail!("daemon on this node needs an update for the built-in PR viewer");
    }
    call_as(
        conn,
        &Request::GithubJobLog {
            url: url.into(),
            job_id,
            lines,
        },
    )
}

/// Executes an explicit user PR review or lifecycle action on the node.
pub fn github_pr_action(
    conn: &mut Connection,
    url: &str,
    action: &crate::github::PrAction,
) -> Result<()> {
    if conn.lacks(protoagent_protocol::cap::PR_ACTIONS) {
        anyhow::bail!("daemon on this node needs an update for PR review actions");
    }
    conn.call(&Request::GithubPrAction {
        url: url.into(),
        action: serde_json::to_value(action)?,
    })?;
    Ok(())
}

/// Writes a new assignment; with `start` it also opens it, with `fork_from` starts it as a
/// fork of that conversation.
pub fn new_assignment(
    conn: &mut Connection,
    workdir: &str,
    spec: NewAssignment,
    start: bool,
    fork_from: Option<String>,
) -> Result<Assignment> {
    call_as(
        conn,
        &Request::AssignmentNew {
            workdir: workdir.into(),
            spec,
            start,
            fork_from,
        },
    )
}

/// Starts (or reuses) the assignment's session and records what the daemon reports: the agent
/// session id if it was unknown, the time it was opened, status running.
pub fn open_assignment(conn: &mut Connection, workdir: &str, key: &str) -> Result<Assignment> {
    call_as(
        conn,
        &Request::AssignmentOpen {
            workdir: workdir.into(),
            key: key.into(),
        },
    )
}

/// Applies `patch` (only its `Some` fields) to the assignment `key` in `workdir`.
///
/// ```no_run
/// use protoagent_protocol::AssignmentPatch;
///
/// let (mut conn, _) = protoagent_core::client::daemon::connect_fresh()?;
/// let patch = AssignmentPatch { name: Some("renamed".into()), ..Default::default() };
/// protoagent_core::client::daemon::update_assignment(&mut conn, "/path/to/project", "key", patch)?;
/// # Ok::<(), anyhow::Error>(())
/// ```
pub fn update_assignment(
    conn: &mut Connection,
    workdir: &str,
    key: &str,
    patch: AssignmentPatch,
) -> Result<Assignment> {
    call_as(
        conn,
        &Request::AssignmentUpdate {
            workdir: workdir.into(),
            key: key.into(),
            patch,
        },
    )
}

/// Deletes the session, its logs and the assignment with all its data.
pub fn delete_assignment(conn: &mut Connection, workdir: &str, key: &str) -> Result<Assignment> {
    call_as(
        conn,
        &Request::AssignmentDelete {
            workdir: workdir.into(),
            key: key.into(),
        },
    )
}

/// Sets the manual order of the sessions of `workdir`, for every client of this node.
pub fn order_assignments(conn: &mut Connection, workdir: &str, ids: Vec<String>) -> Result<()> {
    conn.call(&Request::AssignmentOrder {
        workdir: workdir.into(),
        ids,
    })?;
    Ok(())
}

/// Saves (adds or updates) a project role via the daemon; returns the role's id.
pub fn role_save(
    conn: &mut Connection,
    workdir: &str,
    role: &crate::roles::Role,
) -> Result<String> {
    call_as(
        conn,
        &Request::RoleSave {
            workdir: workdir.into(),
            role: serde_json::to_value(role)?,
        },
    )
}

/// Deletes role `role_id` from `workdir` via the daemon.
pub fn role_delete(conn: &mut Connection, workdir: &str, role_id: &str) -> Result<()> {
    conn.call(&Request::RoleDelete {
        workdir: workdir.into(),
        role_id: role_id.into(),
    })?;
    Ok(())
}

/// Toggles `star` on role `role_id` in `workdir` via the daemon.
pub fn role_star(conn: &mut Connection, workdir: &str, role_id: &str) -> Result<()> {
    conn.call(&Request::RoleStar {
        workdir: workdir.into(),
        role_id: role_id.into(),
    })?;
    Ok(())
}

/// Stamps `last_run_at` on role `role_id` in `workdir` via the daemon.
pub fn role_mark_run(conn: &mut Connection, workdir: &str, role_id: &str) -> Result<()> {
    conn.call(&Request::RoleMarkRun {
        workdir: workdir.into(),
        role_id: role_id.into(),
    })?;
    Ok(())
}

/// Writes the project-layer memory budget for `agent` in `workdir` via the daemon.
pub fn budget_set(
    conn: &mut Connection,
    workdir: &str,
    agent: &str,
    high: &str,
    max: &str,
) -> Result<()> {
    conn.call(&Request::BudgetSet {
        workdir: workdir.into(),
        agent: agent.into(),
        high: high.into(),
        max: max.into(),
    })?;
    Ok(())
}

/// Queries daemon-owned autonomous intake health and enriched wave-queue status for `workdir`.
/// Returns `Ok(None)` when the daemon predates `cap::INTAKE_STATUS`.
pub fn intake_status(
    conn: &mut Connection,
    workdir: &str,
) -> Result<Option<protoagent_protocol::IntakeStatus>> {
    conn.intake_status(workdir)
}

/// Executes a safe intake or wave-pack control action on `workdir`.
pub fn intake_action(
    conn: &mut Connection,
    workdir: &str,
    action: protoagent_protocol::IntakeActionKind,
) -> Result<()> {
    conn.intake_action(workdir, action)
}

#[cfg(test)]
mod tests {
    /// Removes a test's temp dir when the test ends, failed assertions included.
    struct RmDir(std::path::PathBuf);
    impl Drop for RmDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    use super::*;
    use protoagent_protocol::{read_json, write_json, Hello, HelloAck, Response, PROTO_VERSION};

    /// A daemon from before `Request::Assignments` rejects it; the project request still
    /// lists the assignments (#309).
    #[test]
    fn assignments_fall_back_to_the_project_on_an_older_daemon() {
        let dir = std::env::temp_dir().join(format!("pa-old-daemon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let _rm = RmDir(dir.clone());
        let sock = dir.join("d.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let _: Hello = read_json(&mut s).expect("hello");
            let ack = HelloAck {
                proto: PROTO_VERSION,
                server: "old".into(),
                caps: None,
            };
            write_json(&mut s, &ack).expect("ack");
            // what an old daemon's serde says, with id 0 since it could not read the id
            let _: serde_json::Value = read_json(&mut s).expect("assignments request");
            let unknown = Response {
                error: Some("unknown variant `assignments`".into()),
                ..Default::default()
            };
            write_json(&mut s, &unknown).expect("error");
            let req: serde_json::Value = read_json(&mut s).expect("project request");
            assert_eq!(req["action"], "project");
            let snap = ProjectSnapshot {
                assignments: vec![Assignment {
                    id: "a1".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let ok = Response {
                id: req["id"].as_u64().expect("id"),
                ok: true,
                data: Some(serde_json::to_value(snap).expect("json")),
                ..Default::default()
            };
            write_json(&mut s, &ok).expect("answer");
        });
        let mut conn = Connection::connect_to(&sock).expect("connect");
        let got = assignments(&mut conn, "/w").expect("assignments");
        assert_eq!(
            got.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["a1"]
        );
    }

    /// A daemon that reports its capabilities without `assignments` is asked for the project
    /// directly: no request it would reject goes out first (#614).
    #[test]
    fn assignments_skip_the_request_a_daemon_lacks() {
        let dir = std::env::temp_dir().join(format!("pa-caps-daemon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let _rm = RmDir(dir.clone());
        let sock = dir.join("d.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let _: Hello = read_json(&mut s).expect("hello");
            let ack = HelloAck {
                proto: PROTO_VERSION,
                server: "new".into(),
                caps: Some(vec![protoagent_protocol::cap::LINEAR.into()]),
            };
            write_json(&mut s, &ack).expect("ack");
            let req: serde_json::Value = read_json(&mut s).expect("project request");
            assert_eq!(req["action"], "project");
            let snap = ProjectSnapshot {
                assignments: vec![Assignment {
                    id: "a1".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let ok = Response {
                id: req["id"].as_u64().expect("id"),
                ok: true,
                data: Some(serde_json::to_value(snap).expect("json")),
                ..Default::default()
            };
            write_json(&mut s, &ok).expect("answer");
        });
        let mut conn = Connection::connect_to(&sock).expect("connect");
        assert_eq!(
            conn.supports(protoagent_protocol::cap::ASSIGNMENTS),
            Some(false)
        );
        let got = assignments(&mut conn, "/w").expect("assignments");
        assert_eq!(
            got.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["a1"]
        );
    }

    /// A daemon that reports its capabilities without `linear` is not asked: the links stay
    /// plain and no request it would reject goes out (#625).
    #[test]
    fn linear_skips_the_request_a_daemon_lacks() {
        let dir = std::env::temp_dir().join(format!("pa-caps-linear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let _rm = RmDir(dir.clone());
        let sock = dir.join("d.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let _: Hello = read_json(&mut s).expect("hello");
            let ack = HelloAck {
                proto: PROTO_VERSION,
                server: "new".into(),
                caps: Some(vec![protoagent_protocol::cap::ASSIGNMENTS.into()]),
            };
            write_json(&mut s, &ack).expect("ack");
            // any request that arrives is one the client should have skipped
            if let Ok::<serde_json::Value, _>(req) = read_json(&mut s) {
                let err = Response {
                    id: req["id"].as_u64().unwrap_or(0),
                    error: Some("linear was asked of a daemon that lacks it".into()),
                    ..Default::default()
                };
                let _ = write_json(&mut s, &err);
            }
        });
        let mut conn = Connection::connect_to(&sock).expect("connect");
        assert!(conn.lacks(protoagent_protocol::cap::LINEAR));
        let got = linear(&mut conn, Vec::new()).expect("linear");
        assert_eq!(
            serde_json::to_value(got).expect("json"),
            serde_json::to_value(crate::linear::View::default()).expect("json")
        );
    }
}
