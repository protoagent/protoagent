//! Remote nodes this machine knows: `<home>/nodes.json`, plus the connection states
//! and the add-node checks a client shows for them (docs/components/fleet.md, M6 stage 4).
//!
//! A node is reached through an SSH tunnel to its daemon's unix socket (`crate::client::tunnel`).
//! The file holds the ssh host and the remote socket path only: keys stay with ssh-agent and
//! `~/.ssh`, host keys with `known_hosts`, which this code never touches.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Maximum wall-clock duration for a `protoagent node-info` SSH probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(25);
/// How often `probe_cancellable` checks child exit and stop signals.
const PROBE_POLL: Duration = Duration::from_millis(50);
/// Maximum bytes retained from a probe's stdout or stderr while draining to EOF.
const PROBE_OUT_LIMIT: usize = 64 * 1024;

/// 2: TLS `port` and `fingerprint` gave way to the ssh host and the remote socket path.
const VERSION: u32 = 2;
/// The always-present local node of PLAN §3.10; a remote one cannot take its name.
pub const LOCAL: &str = "local";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// Stable name, `--node <id>`.
    pub id: String,
    /// What `ssh` gets: an alias from `~/.ssh/config`, `host` or `user@host`.
    pub host: String,
    /// Absolute path of the daemon socket on the node, from `protoagent node-info`.
    pub socket: String,
    /// Display name in the UI; empty: the id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Key of the UI's node icon set (`NODE_ICONS`); empty or unknown: the name's first letter.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
}

impl Node {
    /// The same tunnel: id, host and socket match (label and icon are only looks).
    pub fn same_link(&self, o: &Node) -> bool {
        (&self.id, &self.host, &self.socket) == (&o.id, &o.host, &o.socket)
    }
}

/// What `protoagent node-info` prints on the node, one JSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub socket: String,
    pub proto: u16,
    /// The node's protoagent version, for "update protoagent on the node".
    pub version: String,
}

impl NodeInfo {
    /// This machine's answer: starts the daemon if needed, so the socket exists.
    pub fn here() -> Result<Self> {
        protoagent_protocol::client::connect_or_spawn()?;
        Ok(NodeInfo {
            socket: protoagent_protocol::client::sock_path()
                .to_string_lossy()
                .into_owned(),
            proto: protoagent_protocol::PROTO_VERSION,
            version: protoagent_protocol::VERSION.into(),
        })
    }
}

/// The connection state of a node as the fleet UI shows it (docs/ui/FLEET-DESIGN.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeState {
    /// First attempt, nothing failed yet.
    Connecting,
    Connected,
    /// A live tunnel dropped; waiting briefly for one quiet automatic retry. Input to the node's
    /// sessions is blocked until it is back, not buffered.
    Reconnecting {
        attempt: u32,
        /// Unix seconds of the next try.
        retry_at: u64,
        error: String,
    },
    /// Unreachable; no automatic retries until the user reconnects. Sessions show their last known state.
    Offline {
        error: String,
        /// Unix seconds of the last time the tunnel was up; 0 if never.
        last_seen: u64,
    },
    /// The node refused the key. ssh runs in batch mode, so no prompt could help.
    AuthFailed {
        error: String,
    },
    /// The host key is not in `known_hosts` (or changed). Never accepted on the user's behalf.
    HostKeyUnknown {
        error: String,
    },
    /// `protoagent` is not on the node's non-interactive PATH.
    NoProtoagent {
        error: String,
    },
    /// The node speaks another protocol version; `node_proto` is None for a build that
    /// does not know `node-info`.
    Outdated {
        node_version: String,
        node_proto: Option<u16>,
    },
}

impl NodeState {
    /// Offline, never seen up: what a failed attempt reports (the tunnel loop keeps `last_seen`).
    pub fn offline(error: impl Into<String>) -> Self {
        NodeState::Offline {
            error: error.into(),
            last_seen: 0,
        }
    }

    /// The state word of the design's vocabulary.
    pub fn word(&self) -> &'static str {
        match self {
            NodeState::Connecting => "connecting",
            NodeState::Connected => "connected",
            NodeState::Reconnecting { .. } => "reconnecting",
            NodeState::Offline { .. } => "offline",
            NodeState::AuthFailed { .. } => "auth failed",
            NodeState::HostKeyUnknown { .. } => "unknown host key",
            NodeState::NoProtoagent { .. } => "no protoagent",
            NodeState::Outdated { .. } => "outdated",
        }
    }

    /// Only the user can fix it: no automatic retries, the UI offers "Test again".
    pub fn needs_user(&self) -> bool {
        matches!(
            self,
            NodeState::AuthFailed { .. }
                | NodeState::HostKeyUnknown { .. }
                | NodeState::NoProtoagent { .. }
                | NodeState::Outdated { .. }
        )
    }

    /// True when the tunnel supervisor has stopped automatic retries and is waiting for an
    /// explicit user action (`Connect` / `Test again` / `Tunnel::retry_now`).
    pub fn is_parked(&self) -> bool {
        self.needs_user() || matches!(self, NodeState::Offline { .. })
    }

    /// True when a direct `Connect` retry action is actionable (not already connecting and not
    /// blocked on auth/host-key/install/version repair).
    pub fn can_connect(&self) -> bool {
        matches!(
            self,
            NodeState::Offline { .. } | NodeState::Reconnecting { .. }
        )
    }

    /// The text under the word: ssh's own message, or the two versions.
    pub fn detail(&self) -> String {
        match self {
            NodeState::Connecting | NodeState::Connected => String::new(),
            NodeState::Reconnecting { error, .. }
            | NodeState::Offline { error, .. }
            | NodeState::AuthFailed { error }
            | NodeState::HostKeyUnknown { error }
            | NodeState::NoProtoagent { error } => error.clone(),
            NodeState::Outdated {
                node_version,
                node_proto,
            } => format!(
                "node: protoagent {} (protocol {}), here: {} (protocol {})",
                if node_version.is_empty() {
                    "?"
                } else {
                    node_version
                },
                node_proto.map_or("?".into(), |p| p.to_string()),
                protoagent_protocol::VERSION,
                protoagent_protocol::PROTO_VERSION
            ),
        }
    }
}

/// The state behind a failed `ssh` run, from its exit code and stderr.
pub fn classify(code: Option<i32>, stderr: &str) -> NodeState {
    let error = stderr.trim().to_string();
    let has = |s: &str| stderr.contains(s);
    if has("Host key verification failed")
        || has("host key is known")
        || has("REMOTE HOST IDENTIFICATION HAS CHANGED")
    {
        NodeState::HostKeyUnknown { error }
    } else if has("Permission denied") {
        NodeState::AuthFailed { error }
    } else if code == Some(127) || has("command not found") {
        NodeState::NoProtoagent { error }
    } else if has("unrecognized subcommand") {
        NodeState::Outdated {
            node_version: String::new(),
            node_proto: None,
        }
    } else {
        NodeState::offline(error)
    }
}

/// The add-node checks, in order (the design's step list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// ssh logs in (batch mode, known host key)
    Ssh,
    /// `protoagent node-info` runs on the node
    Protoagent,
    /// its protocol matches ours
    Version,
    /// a tunnel to its socket passes the handshake
    Socket,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Step::Ssh => "ssh",
            Step::Protoagent => "protoagent node-info",
            Step::Version => "protocol version",
            Step::Socket => "daemon socket",
        }
    }
}

/// How a step ended: a short result (latency, version) or the state it failed with.
pub type Report<'a> = &'a mut dyn FnMut(Step, Result<String, &NodeState>);

/// `ssh` with the options every non-interactive call shares: never prompt, give up on a dead
/// host in 10 s, and detect half-open links via keepalives (`ServerAliveInterval=5`,
/// `ServerAliveCountMax=3`). The caller appends `-- host`; `--` keeps a host from ever being
/// read as an option.
pub fn ssh() -> Command {
    let mut c = Command::new("ssh");
    c.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=3",
    ])
    .stdin(Stdio::null());
    c
}

fn drain_pipe<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: usize,
    keep_tail: bool,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut r) = pipe {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = r.read(&mut buf) {
                if keep_tail {
                    out.extend_from_slice(&buf[..n]);
                    let over = out.len().saturating_sub(limit);
                    out.drain(..over);
                } else if out.len() < limit {
                    let keep = n.min(limit - out.len());
                    out.extend_from_slice(&buf[..keep]);
                }
            }
        }
        out
    })
}

/// The command `probe` runs on the node. ssh runs it through the login shell without a
/// login: bash skips `~/.profile` and zsh `~/.zshrc`, where `~/.local/bin` (both install
/// scripts put protoagent there) is usually added to PATH. `sh -c '…'` reads the same under
/// bash, zsh, fish and csh; a missing binary still exits 127 (`NoProtoagent`).
const NODE_INFO: &str = r#"sh -c 'PATH="$PATH:$HOME/.local/bin" exec protoagent node-info'"#;

/// Writes `data` to `file` (a plain name, no slashes) in the node's private paste directory
/// over ssh; returns the remote path. Used for clipboard images: the agent on the node reads
/// the node's clipboard, never this machine's.
pub fn upload(host: &str, file: &str, data: &[u8]) -> Result<String> {
    use std::io::Write;
    if file.is_empty()
        || !file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        bail!("bad upload name {file:?}");
    }
    let cmd = format!(
        r#"sh -c 'umask 077; d=/tmp/protoagent-paste-$(id -u); mkdir -p "$d" && cat > "$d/{file}" && echo "$d/{file}"'"#
    );
    let mut child = ssh()
        .args(["--", host, &cmd])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot run ssh")?;
    // stdout is one line and stderr short: writing all of stdin first cannot deadlock
    let mut stdin = child.stdin.take().context("ssh stdin")?;
    let wrote = stdin.write_all(data);
    drop(stdin);
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "upload to {host}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    wrote?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Runs `protoagent node-info` on `host`: steps Ssh, Protoagent and Version.
pub fn probe(host: &str, report: Report) -> Result<NodeInfo, NodeState> {
    probe_cancellable(host, report, &mut |d| {
        if !d.is_zero() {
            std::thread::sleep(d);
        }
        false
    })
}

/// Runs `protoagent node-info` on `host` with a wall-clock bound and cancellation hook.
/// `wait_stop(d)` sleeps up to `d` and returns `true` when the caller wants the probe stopped.
pub(crate) fn probe_cancellable(
    host: &str,
    report: Report,
    wait_stop: &mut dyn FnMut(Duration) -> bool,
) -> Result<NodeInfo, NodeState> {
    probe_cancellable_with_timeout(host, report, PROBE_TIMEOUT, wait_stop)
}

fn probe_cancellable_with_timeout(
    host: &str,
    report: Report,
    timeout: Duration,
    wait_stop: &mut dyn FnMut(Duration) -> bool,
) -> Result<NodeInfo, NodeState> {
    if wait_stop(Duration::ZERO) {
        return Err(NodeState::offline("cancelled"));
    }
    let t0 = Instant::now();
    let deadline = t0 + timeout;
    let mut child = ssh()
        .args(["--", host, NODE_INFO])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| NodeState::offline(format!("cannot run ssh: {e}")))?;
    let stdout = drain_pipe(child.stdout.take(), PROBE_OUT_LIMIT, false);
    let stderr = drain_pipe(child.stderr.take(), PROBE_OUT_LIMIT, true);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let st = NodeState::offline(format!(
                        "ssh probe timed out after {}s",
                        timeout.as_secs()
                    ));
                    report(Step::Ssh, Err(&st));
                    return Err(st);
                }
                let step = PROBE_POLL.min(deadline.saturating_duration_since(now));
                if wait_stop(step) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(NodeState::offline("cancelled"));
                }
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let st = NodeState::offline(format!("ssh wait failed: {e}"));
                report(Step::Ssh, Err(&st));
                return Err(st);
            }
        }
    };
    let out_stdout = stdout.join().unwrap_or_default();
    let out_stderr = stderr.join().unwrap_or_default();
    let ms = format!("{} ms", t0.elapsed().as_millis());
    let fail = |step: Step, st: NodeState, report: Report| {
        report(step, Err(&st));
        Err(st)
    };
    if !status.success() {
        let st = classify(status.code(), &String::from_utf8_lossy(&out_stderr));
        // 255 is ssh's own failure; any other code came from the remote command
        if status.code() == Some(255) && !matches!(st, NodeState::NoProtoagent { .. }) {
            return fail(Step::Ssh, st, report);
        }
        report(Step::Ssh, Ok(ms));
        return fail(Step::Protoagent, st, report);
    }
    report(Step::Ssh, Ok(ms));
    // an answer we cannot read comes from a build older than this format
    let Ok(info) = serde_json::from_slice::<NodeInfo>(&out_stdout) else {
        let st = NodeState::Outdated {
            node_version: String::new(),
            node_proto: None,
        };
        return fail(Step::Protoagent, st, report);
    };
    report(Step::Protoagent, Ok(format!("protoagent {}", info.version)));
    if info.proto != protoagent_protocol::PROTO_VERSION {
        let st = NodeState::Outdated {
            node_version: info.version.clone(),
            node_proto: Some(info.proto),
        };
        return fail(Step::Version, st, report);
    }
    report(Step::Version, Ok(format!("{}, matches", info.proto)));
    Ok(info)
}

/// All add-node steps for `host`: [`probe`], then a tunnel to the reported socket must pass
/// the handshake. Returns the node to save; does not save it. `home`: where the tunnel's
/// local end goes.
pub fn check(home: &Path, id: &str, host: &str, report: Report) -> Result<Node, NodeState> {
    use crate::client::tunnel::{up_timeout, Tunnel};
    let t0 = Instant::now();
    let info = probe(host, report)?;
    let took = t0.elapsed();
    let node = Node {
        id: id.into(),
        host: host.into(),
        socket: info.socket.clone(),
        ..Node::default()
    };
    let tunnel = validate(&node)
        .map(|()| Tunnel::start_probed(home, node.clone(), false, Some((info, took))))
        .map_err(|e| NodeState::offline(format!("{e:#}")));
    // the tunnel's own timeout plus room for its handshake (30 s on a fast link)
    let wait = up_timeout(took) + std::time::Duration::from_secs(10);
    match tunnel.and_then(|t| t.wait_connected(wait)) {
        Ok(()) => {
            report(Step::Socket, Ok(node.socket.clone()));
            Ok(node)
        }
        Err(st) => {
            report(Step::Socket, Err(&st));
            Err(st)
        }
    }
}

/// Local end of the tunnel to node `id`.
pub fn local_sock(home: &Path, id: &str) -> PathBuf {
    home.join("nodes").join(format!("{id}.sock"))
}

/// A known node by id.
pub fn get(home: &Path, id: &str) -> Result<Node> {
    list(home)?
        .into_iter()
        .find(|n| n.id == id)
        .with_context(|| format!("no node {id:?}; see `protoagent node ls`"))
}

#[derive(Serialize, Deserialize)]
struct NodesFile {
    version: u32,
    nodes: Vec<Node>,
    /// this machine's name and icon: it has no entry in `nodes`
    #[serde(default, skip_serializing_if = "Look::is_empty")]
    local: Look,
}

/// This machine's display name and icon, as `Node::label` and `Node::icon` are for a remote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
}

impl Look {
    fn is_empty(&self) -> bool {
        self.label.is_empty() && self.icon.is_empty()
    }
}

/// This machine's look from `nodes.json`; default when the file is missing or unreadable.
pub fn local_look(home: &Path) -> Look {
    crate::paths::read_json_or_set_aside::<NodesFile>(&crate::paths::nodes_file(home))
        .map(|f| f.local)
        .unwrap_or_default()
}

/// A node id: 1–64 of `A-Za-z0-9-_.`, not `local`, not starting with `-` or `.` (it names the
/// tunnel's socket file and goes to `--node`).
pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id != LOCAL
        && !id.starts_with(['-', '.'])
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub(crate) fn validate(n: &Node) -> Result<()> {
    if !valid_id(&n.id) {
        bail!("bad node id {:?}", n.id);
    }
    let host_ok = (1..=253).contains(&n.host.len())
        && !n.host.starts_with('-')
        && n.host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:@".contains(&b));
    if !host_ok {
        bail!("bad node host {:?}", n.host);
    }
    // `-L local:remote` splits on ':'
    let sock_ok = n.socket.starts_with('/')
        && !n
            .socket
            .bytes()
            .any(|b| b == b':' || b.is_ascii_whitespace() || b.is_ascii_control());
    if !sock_ok {
        bail!("bad remote socket path {:?}", n.socket);
    }
    Ok(())
}

/// Known nodes. A damaged file goes aside (`nodes.json.bad`) and reads as empty. Another
/// version or an invalid entry is an error and leaves the file alone.
pub fn list(home: &Path) -> Result<Vec<Node>> {
    let path = crate::paths::nodes_file(home);
    let Some(file) = crate::paths::read_json_or_set_aside::<NodesFile>(&path) else {
        return Ok(Vec::new());
    };
    if file.version != VERSION {
        bail!(
            "{} has version {}, this build reads {VERSION}",
            path.display(),
            file.version
        );
    }
    for n in &file.nodes {
        validate(n).with_context(|| format!("in {}", path.display()))?;
    }
    Ok(file.nodes)
}

/// Writes `nodes`; this machine's look stays as it is.
fn write(home: &Path, nodes: Vec<Node>) -> Result<()> {
    write_with(home, nodes, local_look(home))
}

fn write_with(home: &Path, nodes: Vec<Node>, local: Look) -> Result<()> {
    let file = NodesFile {
        version: VERSION,
        nodes,
        local,
    };
    crate::paths::atomic_write_durable(
        &crate::paths::nodes_file(home),
        &serde_json::to_vec_pretty(&file)?,
    )
}

/// Exclusive flock for read-modify-write; released when the file drops. The UI and CLI both write.
fn lock(home: &Path) -> Result<std::fs::File> {
    crate::paths::ensure_home(home)?;
    crate::paths::lock_file(&home.join("nodes.lock"))
}

/// Adds a node. An id or ssh host already present is refused.
pub fn add(home: &Path, node: Node) -> Result<()> {
    validate(&node)?;
    let _lock = lock(home)?;
    let mut nodes = list(home)?;
    if let Some(old) = nodes
        .iter()
        .find(|n| n.id == node.id || n.host == node.host)
    {
        bail!("node {:?} already exists; remove it first", old.id);
    }
    nodes.push(node);
    write(home, nodes)
}

/// Gives node `id` a new id. A tunnel follows `nodes.json`: the old one closes, a new one opens
/// under the new id; nothing on the node changes.
pub fn rename(home: &Path, id: &str, new_id: &str) -> Result<()> {
    if !valid_id(new_id) {
        bail!("bad node id {new_id:?}: 1–64 of letters, digits, - _ .");
    }
    let _lock = lock(home)?;
    let mut nodes = list(home)?;
    if nodes.iter().any(|n| n.id == new_id) {
        bail!("node {new_id:?} already exists");
    }
    let n = (nodes.iter_mut().find(|n| n.id == id)).with_context(|| format!("no node {id:?}"))?;
    n.id = new_id.into();
    write(home, nodes)
}

/// Sets node `id`'s display name and icon (empty: the id, no icon); `LOCAL` is this machine.
pub fn set_look(home: &Path, id: &str, label: &str, icon: &str) -> Result<()> {
    let _lock = lock(home)?;
    let mut nodes = list(home)?;
    if id == LOCAL {
        let look = Look {
            label: label.trim().into(),
            icon: icon.trim().into(),
        };
        return write_with(home, nodes, look);
    }
    let n = (nodes.iter_mut().find(|n| n.id == id)).with_context(|| format!("no node {id:?}"))?;
    (n.label, n.icon) = (label.trim().into(), icon.trim().into());
    write(home, nodes)
}

/// Forgets a node; `false` if it was not known. A tunnel to it in any process sees the node
/// gone within a second and kills its ssh.
pub fn remove(home: &Path, id: &str) -> Result<bool> {
    let _lock = lock(home)?;
    let mut nodes = list(home)?;
    let before = nodes.len();
    nodes.retain(|n| n.id != id);
    if nodes.len() == before {
        return Ok(false);
    }
    write(home, nodes)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_fields() {
        let ok = Node {
            id: "gpu-box".into(),
            host: "mike@gpu-box.ts.net".into(),
            socket: "/home/mike/.protoagent/daemon.sock".into(),
            ..Default::default()
        };
        validate(&ok).unwrap();
        for id in ["", "local", "-x", ".x", "a/b", "a b"] {
            let n = Node {
                id: id.into(),
                ..ok.clone()
            };
            assert!(validate(&n).is_err(), "{id}");
        }
        for host in ["", "-oProxyCommand=x", "a b", "a/b"] {
            let n = Node {
                host: host.into(),
                ..ok.clone()
            };
            assert!(validate(&n).is_err(), "{host}");
        }
        for socket in ["", "~/.protoagent/daemon.sock", "/a:b", "/a b"] {
            let n = Node {
                socket: socket.into(),
                ..ok.clone()
            };
            assert!(validate(&n).is_err(), "{socket}");
        }
    }

    #[test]
    fn ssh_failures_map_to_design_states() {
        let word = |code, err| classify(Some(code), err).word();
        assert_eq!(
            word(
                255,
                "mike@h: Permission denied (publickey,keyboard-interactive).\n"
            ),
            "auth failed"
        );
        assert_eq!(
            word(255, "Host key verification failed.\n"),
            "unknown host key"
        );
        assert_eq!(
            word(
                255,
                "No ED25519 host key is known for h and you have requested strict checking."
            ),
            "unknown host key"
        );
        assert_eq!(
            word(127, "bash: line 1: protoagent: command not found"),
            "no protoagent"
        );
        assert_eq!(
            word(2, "error: unrecognized subcommand 'node-info'"),
            "outdated"
        );
        assert_eq!(
            word(255, "ssh: connect to host h port 22: No route to host"),
            "offline"
        );
        let auth = classify(Some(255), "Permission denied");
        assert!(auth.needs_user());
        assert!(auth.is_parked());
        assert!(!auth.can_connect());
        assert_eq!(auth.detail(), "Permission denied");

        assert!(!NodeState::Connecting.needs_user());
        assert!(!NodeState::Connecting.is_parked());
        assert!(!NodeState::Connecting.can_connect());

        assert!(!NodeState::Connected.is_parked());
        assert!(!NodeState::Connected.can_connect());

        let offline = classify(Some(255), "Connection refused");
        assert!(!offline.needs_user());
        assert!(offline.is_parked());
        assert!(offline.can_connect());

        let reconnecting = NodeState::Reconnecting {
            attempt: 1,
            retry_at: 10,
            error: "dropped".into(),
        };
        assert!(!reconnecting.needs_user());
        assert!(!reconnecting.is_parked());
        assert!(reconnecting.can_connect());

        for state in [
            classify(Some(255), "Host key verification failed.\n"),
            classify(Some(127), "protoagent: command not found"),
            classify(Some(2), "error: unrecognized subcommand 'node-info'"),
        ] {
            assert!(state.needs_user());
            assert!(state.is_parked());
            assert!(!state.can_connect());
        }
    }
}
