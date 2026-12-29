//! Moving a session from one node to another through the client: export on the source, copy
//! the package file by file, import on the target, then mark the source. Daemons never talk to
//! each other (docs/components/fleet.md, "Session transfer").

use crate::store::Assignment;
use anyhow::{Context, Result};
use protoagent_protocol::client::Connection;
use protoagent_protocol::{AssignmentPatch, MoveFile, MovePackage, MovePlan, Request};
use std::io::{Read, Write};
use std::path::Path;

/// What [`move_session`] is doing, for a progress line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovePhase {
    /// the source stops the session, commits a dirty worktree as WIP and packs it
    Packing,
    /// bytes copied of the package's total
    Copying { done: u64, total: u64 },
    /// the copy is done: what it took
    Copied(CopyStats),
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

/// Sends `files` of the local folder `dir` into package `token` of node `node`.
pub fn upload(
    dst: &mut Connection,
    token: &str,
    dir: &Path,
    files: &[MoveFile],
    node: &str,
) -> Result<()> {
    let mut packed = !dst.lacks(protoagent_protocol::cap::MOVE_PACKED);
    for (i, f) in files.iter().enumerate() {
        let mut src =
            std::fs::File::open(dir.join(&f.name)).with_context(|| format!("read {}", f.name))?;
        let mut off = 0;
        loop {
            let mut data = Vec::new();
            (&mut src)
                .take(protoagent_protocol::MOVE_CHUNK_PACKED as u64)
                .read_to_end(&mut data)?;
            // an empty file still has to exist there
            if data.is_empty() && off > 0 {
                break;
            }
            let n = data.len() as u64;
            let chunk = Chunk {
                file: i,
                off,
                data,
                packed: None,
            };
            write_chunk(dst, &mut packed, token, &f.name, &chunk, node)?;
            off += n;
            if n == 0 {
                break;
            }
        }
    }
    Ok(())
}

/// Reads `files` of package `token` of node `node` into the local folder `dir`, which must exist.
/// The caller checks the names and the sizes: they come from the node.
pub fn download(
    src: &mut Connection,
    token: &str,
    files: &[MoveFile],
    dir: &Path,
    node: &str,
) -> Result<()> {
    let mut packed = !src.lacks(protoagent_protocol::cap::MOVE_PACKED);
    for f in files {
        let mut out = std::fs::File::create(dir.join(&f.name))
            .with_context(|| format!("write {}", f.name))?;
        let mut off = 0;
        while off < f.size {
            let (data, _) = read_chunk(src, &mut packed, token, &f.name, off, node)?;
            anyhow::ensure!(!data.is_empty(), "{node}: {} ended early", f.name);
            off += data.len() as u64;
            anyhow::ensure!(off <= f.size, "{node}: {} is longer than told", f.name);
            out.write_all(&data)?;
        }
    }
    Ok(())
}

/// An `origin` URL without the user and password of `https://user:token@host/…`: it goes to
/// another node. An ssh URL keeps its user, which is part of the address.
pub fn without_credentials(url: &str) -> String {
    let http = url
        .split_once("://")
        .filter(|(scheme, _)| scheme.to_ascii_lowercase().starts_with("http"));
    let Some((scheme, rest)) = http else {
        return url.to_string();
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    format!("{scheme}://{host}{path}")
}

/// The project of this machine's daemon home `home` whose checkout has `remote` as its `origin`.
pub fn local_project_for_remote(home: &Path, remote: &str) -> Option<String> {
    crate::project::summaries(home)
        .into_iter()
        .filter(|p| !p.general)
        .map(|p| p.path)
        .find(|path| origin_of(path).is_some_and(|o| same_remote(&without_credentials(&o), remote)))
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

/// One chunk read from the source.
struct Chunk {
    /// index into the package's files
    file: usize,
    off: u64,
    data: Vec<u8>,
    /// the source's [`protoagent_protocol::pack_chunk`] string, forwarded as is to a target
    /// that takes it
    packed: Option<String>,
}

/// Chunks read ahead of the writes: the source reads while the target writes.
const READ_AHEAD: usize = 4;

/// How a copy went: bytes of the package, bytes on each wire, time taken.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopyStats {
    pub bytes: u64,
    /// read from the source / written to the target, as sent (packed or a JSON array)
    pub read_wire: u64,
    pub write_wire: u64,
    pub ms: u64,
}

/// Copies the package's files from `src` to `dst`: one thread reads, this one writes, so each
/// side's round trips overlap the other's. Packed chunks where the daemon has them.
fn copy_package(
    src: &mut Connection,
    dst: &mut Connection,
    pkg: &MovePackage,
    m: &MoveReq,
    total: u64,
    progress: &mut impl FnMut(MovePhase),
) -> Result<CopyStats> {
    let started = std::time::Instant::now();
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Chunk>>(READ_AHEAD);
    let mut stats = CopyStats::default();
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut packed = !src.lacks(protoagent_protocol::cap::MOVE_PACKED);
            let mut wire = 0;
            for (i, f) in pkg.files.iter().enumerate() {
                let mut off = 0;
                while off < f.size {
                    let r = read_chunk(src, &mut packed, &pkg.token, &f.name, off, m.from)
                        .and_then(|(data, p)| {
                            anyhow::ensure!(!data.is_empty(), "{}: {} ended early", m.from, f.name);
                            Ok(Chunk {
                                file: i,
                                off,
                                data,
                                packed: p,
                            })
                        });
                    let n = r.as_ref().map_or(0, |c| c.data.len() as u64);
                    wire += r.as_ref().map_or(0, wire_len);
                    let failed = r.is_err();
                    // the writer stopped (it failed): nothing more to read
                    if tx.send(r).is_err() || failed {
                        return wire;
                    }
                    off += n;
                }
            }
            wire
        });
        let mut packed = !dst.lacks(protoagent_protocol::cap::MOVE_PACKED);
        // ends when the reader is done and drops `tx`; an error returns and drops `rx`
        for chunk in rx {
            let c = chunk?;
            let name = &pkg.files[c.file].name;
            stats.write_wire += write_chunk(dst, &mut packed, &pkg.token, name, &c, m.to)?;
            stats.bytes += c.data.len() as u64;
            progress(MovePhase::Copying {
                done: stats.bytes,
                total,
            });
        }
        stats.read_wire = reader.join().unwrap_or_default();
        Ok::<_, anyhow::Error>(())
    })?;
    stats.ms = started.elapsed().as_millis() as u64;
    Ok(stats)
}

/// The bytes a chunk took on the source's wire: its packed string, else its JSON array
/// (about 3.5 bytes a byte; an estimate, only for the stats).
fn wire_len(c: &Chunk) -> u64 {
    c.packed
        .as_ref()
        .map_or(c.data.len() as u64 * 7 / 2, |p| p.len() as u64)
}

/// A chunk of package file `name` from `off`, with its packed form: `MoveReadPacked` while
/// `packed`, else (or once the daemon turns out not to know it) `MoveRead`.
fn read_chunk(
    src: &mut Connection,
    packed: &mut bool,
    token: &str,
    name: &str,
    off: u64,
    node: &str,
) -> Result<(Vec<u8>, Option<String>)> {
    if *packed {
        let req = Request::MoveReadPacked {
            token: token.into(),
            name: name.into(),
            off,
        };
        match src.call(&req) {
            Err(e) if protoagent_protocol::is_unknown_request(&e) => *packed = false,
            r => {
                let s: String = serde_json::from_value(r?.data.unwrap_or_default())?;
                return Ok((protoagent_protocol::unpack_chunk(&s)?, Some(s)));
            }
        }
    }
    let req = Request::MoveRead {
        token: token.into(),
        name: name.into(),
        off,
    };
    Ok((call_as(src, &req, node)?, None))
}

/// Writes chunk `c` into package file `name`: `MoveWritePacked` while `packed` (the source's
/// packed string as is, if it has one), else `MoveWrite`. Returns the bytes sent.
fn write_chunk(
    dst: &mut Connection,
    packed: &mut bool,
    token: &str,
    name: &str,
    c: &Chunk,
    node: &str,
) -> Result<u64> {
    if *packed {
        let data = c
            .packed
            .clone()
            .unwrap_or_else(|| protoagent_protocol::pack_chunk(&c.data));
        let n = data.len() as u64;
        let req = Request::MoveWritePacked {
            token: token.into(),
            name: name.into(),
            off: c.off,
            data,
        };
        match dst.call(&req) {
            Err(e) if protoagent_protocol::is_unknown_request(&e) => *packed = false,
            r => return r.map(|_| n),
        }
    }
    // a MoveWrite frame holds a JSON array: up to 4 bytes a byte, so legacy chunks stay small
    for (k, part) in c.data.chunks(protoagent_protocol::MOVE_CHUNK).enumerate() {
        let req = Request::MoveWrite {
            token: token.into(),
            name: name.into(),
            off: c.off + (k * protoagent_protocol::MOVE_CHUNK) as u64,
            data: part.to_vec(),
        };
        call_as::<serde_json::Value>(dst, &req, node)?;
    }
    Ok(c.data.len() as u64 * 7 / 2)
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
    progress(MovePhase::Copying { done: 0, total });
    let stats = copy_package(src, dst, &pkg, m, total, &mut progress)?;
    progress(MovePhase::Copied(stats));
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
    fn a_token_in_the_origin_url_stays_here() {
        for (url, want) in [
            (
                "https://me:tok@github.com/o/r.git",
                "https://github.com/o/r.git",
            ),
            ("https://tok@github.com/o/r", "https://github.com/o/r"),
            ("HTTP://a:b@c@host:80/x", "HTTP://host:80/x"),
            ("https://github.com/o/r@v1", "https://github.com/o/r@v1"),
            ("git@github.com:o/r.git", "git@github.com:o/r.git"),
            ("ssh://git@host/o/r", "ssh://git@host/o/r"),
            ("/srv/git/r.git", "/srv/git/r.git"),
        ] {
            assert_eq!(without_credentials(url), want);
        }
    }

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
