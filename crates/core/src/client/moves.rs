//! Moving a session from one node to another through the client: export on the source, copy
//! the package file by file, import on the target, then mark the source. Daemons never talk to
//! each other (docs/components/fleet.md, "Перенос сессии").

use crate::store::Assignment;
use anyhow::Result;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{AssignmentPatch, MovePackage, MovePlan, Request};

/// What [`move_session`] is doing, for a progress line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovePhase {
    /// the source stops the session, commits a dirty worktree as WIP and packs it
    Packing,
    /// bytes copied of the package's total
    Copying { done: u64, total: u64 },
    /// the target unpacks it and starts the session
    Starting,
}

/// One move: assignment `key` of project `workdir` on the source, into project `dest` on the
/// target. `from` and `to` are the client's names of the nodes: `to` marks the source
/// assignment (`moved_to`) and the WIP commit, both name a node that needs an update.
pub struct MoveReq<'a> {
    pub workdir: &'a str,
    pub key: &'a str,
    pub dest: &'a str,
    pub from: &'a str,
    pub to: &'a str,
}

fn call_as<T: serde::de::DeserializeOwned>(
    conn: &mut Connection,
    req: &Request,
    node: &str,
) -> Result<T> {
    match conn.call(req) {
        Err(e) if protoagent_protocol::is_unknown_request(&e) => {
            anyhow::bail!("{node} cannot move sessions: update protoagent on {node}")
        }
        r => Ok(serde_json::from_value(r?.data.unwrap_or_default())?),
    }
}

/// What moving the session would carry; changes nothing on the source.
pub fn plan(src: &mut Connection, workdir: &str, key: &str, from: &str) -> Result<MovePlan> {
    let req = Request::MovePlan {
        workdir: workdir.into(),
        key: key.into(),
    };
    call_as(src, &req, from)
}

/// The target's project whose checkout has `remote` as its `origin`: the projects come from
/// the target, their remotes from `git` here, so `dst` must be the local daemon.
pub fn project_for_remote(dst: &mut Connection, remote: &str) -> Result<Option<String>> {
    if remote.is_empty() {
        return Ok(None);
    }
    let projects = super::daemon::projects(dst)?;
    Ok(projects
        .into_iter()
        .filter(|p| !p.general)
        .map(|p| p.path)
        .find(|path| origin_of(path).is_some_and(|o| same_remote(&o, remote))))
}

/// This machine's short host name, the `to` of a move into it; "this machine" if unknown.
pub fn this_node_name() -> String {
    let out = protoagent_sys::output(std::process::Command::new("hostname").arg("-s"));
    out.ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "this machine".into())
}

fn origin_of(dir: &str) -> Option<String> {
    let out = protoagent_sys::output(
        std::process::Command::new("git").args(["-C", dir, "remote", "get-url", "origin"]),
    )
    .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Two `origin` URLs of one repository: the same GitHub (owner, repo) over ssh or https, or
/// the same URL up to a trailing `/` or `.git`.
fn same_remote(a: &str, b: &str) -> bool {
    use crate::github::parse_remote;
    match (parse_remote(a), parse_remote(b)) {
        (Some(x), Some(y)) => x.0.eq_ignore_ascii_case(&y.0) && x.1.eq_ignore_ascii_case(&y.1),
        _ => {
            let norm = |s: &str| {
                let s = s.trim().trim_end_matches('/');
                s.strip_suffix(".git").unwrap_or(s).to_string()
            };
            norm(a) == norm(b)
        }
    }
}

/// Moves the session and returns the target's new assignment. The source is stopped by the
/// export; if a later step fails it stays stopped there and unmarked, and Start resumes it.
pub fn move_session(
    src: &mut Connection,
    dst: &mut Connection,
    m: &MoveReq,
    mut progress: impl FnMut(MovePhase),
) -> Result<Assignment> {
    progress(MovePhase::Packing);
    let export = Request::MoveExport {
        workdir: m.workdir.into(),
        key: m.key.into(),
        to: m.to.into(),
    };
    let pkg: MovePackage = call_as(src, &export, m.from)?;
    let total = pkg.files.iter().map(|f| f.size).sum();
    let mut done = 0;
    progress(MovePhase::Copying { done, total });
    for f in &pkg.files {
        let mut off = 0;
        while off < f.size {
            let read = Request::MoveRead {
                token: pkg.token.clone(),
                name: f.name.clone(),
                off,
            };
            let data: Vec<u8> = call_as(src, &read, m.from)?;
            anyhow::ensure!(!data.is_empty(), "{}: {} ended early", m.from, f.name);
            let n = data.len() as u64;
            let write = Request::MoveWrite {
                token: pkg.token.clone(),
                name: f.name.clone(),
                off,
                data,
            };
            call_as::<serde_json::Value>(dst, &write, m.to)?;
            off += n;
            done += n;
            progress(MovePhase::Copying { done, total });
        }
    }
    progress(MovePhase::Starting);
    let import = Request::MoveImport {
        workdir: m.dest.into(),
        package: pkg,
    };
    let a: Assignment = call_as(dst, &import, m.to)?;
    let mark = AssignmentPatch {
        moved_to: Some(m.to.into()),
        ..Default::default()
    };
    // the move is done; an unmarked source only shows as stopped
    let _ = super::daemon::update_assignment(src, m.workdir, m.key, mark);
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_remote_across_ssh_https_and_suffixes() {
        assert!(same_remote(
            "git@github.com:Mike/Repo.git",
            "https://github.com/mike/repo"
        ));
        assert!(!same_remote(
            "git@github.com:mike/repo.git",
            "git@github.com:mike/other.git"
        ));
        assert!(same_remote("/srv/git/r.git/", "/srv/git/r"));
        assert!(!same_remote("/srv/git/a", "/srv/git/b"));
    }
}
