//! The fleet in this window (M6 stage 5, docs/ui/FLEET-DESIGN.md): the remote nodes of
//! `nodes.json`, their tunnel states and what only the node screen shows (latency, machine
//! gauges). Their projects, sessions and GitHub live in `App::nodes` like the local node's;
//! the tunnels themselves in `daemon`'s registry.

use crate::{daemon, Daemon, NodeId};
use protoagent_core::client::nodes::{self, Node, NodeState};
use protoagent_core::client::tunnel::Tunnel;
use protoagent_protocol::Machine;
use std::time::Instant;

/// A remote node of this window.
pub struct Remote {
    pub node: Node,
    /// the tunnel's state as of the last tick
    pub state: NodeState,
    /// one Health round trip through the tunnel, from the last poll
    pub latency_ms: u64,
    pub machine: Option<Machine>,
    /// unix seconds of the last answer; 0 = never
    pub seen: i64,
    /// a poll is in flight
    pub busy: bool,
}

impl Remote {
    pub fn id(&self) -> NodeId {
        NodeId::new(&self.node.id)
    }

    pub fn live(&self) -> bool {
        self.state == NodeState::Connected
    }
}

/// Whether a file with stat key `now` differs from the one last read (`seen`); records `now`.
fn file_changed<K: PartialEq>(seen: &mut Option<K>, now: K) -> bool {
    if seen.as_ref() == Some(&now) {
        return false;
    }
    *seen = Some(now);
    true
}

/// The remote nodes, in `nodes.json` order.
#[derive(Default)]
pub struct Fleet {
    pub nodes: Vec<Remote>,
    /// (mtime, len) of `nodes.json` at the last read; None = not read yet
    nodes_key: Option<Option<(std::time::SystemTime, u64)>>,
    /// this machine's gauges, read while its node screen is open
    pub local_machine: Option<Machine>,
}

impl Fleet {
    pub fn get(&self, id: &NodeId) -> Option<&Remote> {
        self.nodes.iter().find(|n| n.node.id == id.as_str())
    }

    pub fn get_mut(&mut self, id: &NodeId) -> Option<&mut Remote> {
        self.nodes.iter_mut().find(|n| n.node.id == id.as_str())
    }

    /// Follows `nodes.json` (the CLI adds and removes nodes too): a tunnel per node in it.
    /// Returns (added, removed, state changes as (id, before, now)).
    pub fn sync(&mut self) -> Sync {
        let mut out = Sync::default();
        // nodes.json changes only on `node add/rm`: a stat per Tick, a read when it changed
        let path = protoagent_core::paths::nodes_file(crate::home());
        let key = std::fs::metadata(&path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let fresh = file_changed(&mut self.nodes_key, key).then(|| nodes::list(crate::home()));
        // an unreadable file keeps what runs: a typo there must not drop every tunnel
        if let Some(Ok(list)) = fresh {
            self.nodes.retain(|v| {
                let keep = list.contains(&v.node);
                if !keep {
                    daemon::set_tunnel(&v.id(), None);
                    out.removed.push(v.id());
                }
                keep
            });
            for n in list {
                let id = NodeId::new(&n.id);
                if self.get(&id).is_none() {
                    daemon::set_tunnel(&id, Some(Tunnel::start(crate::home(), n.clone(), true)));
                    self.nodes.push(Remote {
                        node: n,
                        state: NodeState::Connecting,
                        latency_ms: 0,
                        machine: None,
                        seen: 0,
                        busy: false,
                    });
                    out.added.push(id);
                }
            }
        }
        for v in &mut self.nodes {
            let Some(now) = daemon::tunnel(&v.id()).map(|t| t.state()) else {
                continue;
            };
            if now != v.state {
                out.changed.push((v.id(), v.state.clone(), now.clone()));
                v.state = now;
            }
        }
        out
    }

    /// Is `node` reachable now? This machine always counts: its daemon being down has its own
    /// banner and its own start button.
    pub fn live(&self, node: &NodeId) -> bool {
        node.is_local() || self.get(node).is_some_and(Remote::live)
    }
}

/// What `Fleet::sync` saw change.
#[derive(Default)]
pub struct Sync {
    pub added: Vec<NodeId>,
    pub removed: Vec<NodeId>,
    pub changed: Vec<(NodeId, NodeState, NodeState)>,
}

/// One poll of a node for its screen: latency of a Health round trip and the machine gauges
/// (None from a daemon without `machine`: the screen then shows facts only).
pub fn poll(d: &Daemon) -> anyhow::Result<(u64, Option<Machine>)> {
    let mut c = d.connect()?;
    let t0 = Instant::now();
    c.call(&protoagent_protocol::Request::Health)?;
    let ms = t0.elapsed().as_millis() as u64;
    Ok((ms, protoagent_core::client::daemon::machine(&mut c).ok()))
}

/// This machine's host name for the rail's node header, read once: the rail shows it every
/// frame.
pub fn hostname() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    // tests: a fixed name, so snapshots do not depend on the machine
    NAME.get_or_init(|| match cfg!(test) {
        true => "this-host".into(),
        false => read_hostname(),
    })
    .clone()
}

fn read_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the pointer and length describe `buf`; gethostname writes at most that many bytes.
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    match std::str::from_utf8(&buf[..end]) {
        Ok(h) if r == 0 && !h.is_empty() => h.to_string(),
        _ => "this machine".into(),
    }
}

/// Opens `ssh <host>` in a terminal window, for what only the user may answer (a new host
/// key, a password). protoagent itself never accepts a key.
pub fn open_shell(host: &str) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "tell application \"Terminal\" to do script \"ssh {}\"",
            host.replace(['"', '\\'], "")
        );
        std::process::Command::new("osascript")
            .args(["-e", &script])
            .spawn()?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        // `--` keeps a host from being read as an option (nodes::validate refuses `-` too)
        let tries: [(&str, &[&str]); 4] = [
            ("x-terminal-emulator", &["-e", "ssh", "--"]),
            ("gnome-terminal", &["--", "ssh", "--"]),
            ("konsole", &["-e", "ssh", "--"]),
            ("xterm", &["-e", "ssh", "--"]),
        ];
        for (bin, args) in tries {
            if std::process::Command::new(bin)
                .args(args)
                .arg(host)
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }
        anyhow::bail!("no terminal found: run `ssh {host}` yourself")
    }
}

/// Hosts of `~/.ssh/config` (`Host` lines without wildcards) with their `HostName`/`User`/
/// `Port`, for the add-node suggestions: (alias, "user@host · port N").
pub fn ssh_config_hosts() -> Vec<(String, String)> {
    let path = std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join(".ssh/config");
    suggestions(&std::fs::read_to_string(path).unwrap_or_default())
}

fn parse_ssh_config(src: &str) -> Vec<(String, String, String, String)> {
    // (alias, HostName, User, Port); a setting applies to every alias of its `Host` line
    let mut out: Vec<(String, String, String, String)> = Vec::new();
    let mut block = 0;
    for line in src.lines() {
        let line = line.trim();
        let Some((k, v)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        let v = v.trim().trim_start_matches('=').trim();
        let k = k.to_ascii_lowercase();
        if k == "host" {
            block = out.len();
            for h in v
                .split_whitespace()
                .filter(|h| !h.contains(['*', '?', '!']))
            {
                out.push((h.into(), String::new(), String::new(), String::new()));
            }
            continue;
        }
        for e in &mut out[block..] {
            match k.as_str() {
                "hostname" => e.1 = v.into(),
                "user" => e.2 = v.into(),
                "port" => e.3 = v.into(),
                _ => {}
            }
        }
    }
    out
}

fn suggestions(src: &str) -> Vec<(String, String)> {
    parse_ssh_config(src)
        .into_iter()
        .map(|(alias, host, user, port)| {
            let host = if host.is_empty() { alias.clone() } else { host };
            let mut t = if user.is_empty() {
                host
            } else {
                format!("{user}@{host}")
            };
            if !port.is_empty() && port != "22" {
                t += &format!(" · port {port}");
            }
            (alias, t)
        })
        .collect()
}

/// A node id for `host`: the host part, without the user, made of the allowed characters.
pub fn id_for(host: &str) -> String {
    let h = host.rsplit('@').next().unwrap_or(host);
    let id: String = h
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    id.trim_start_matches(['-', '.']).chars().take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_changed_reads_once_per_new_key() {
        let mut seen = None;
        assert!(file_changed(&mut seen, Some((1, 10))), "first call reads");
        assert!(
            !file_changed(&mut seen, Some((1, 10))),
            "same stat: no read"
        );
        assert!(file_changed(&mut seen, Some((2, 10))), "new mtime");
        assert!(file_changed(&mut seen, None), "file removed");
        assert!(!file_changed(&mut seen, None));
    }

    #[test]
    fn ssh_config_suggestions() {
        let cfg = "Host *\n  ServerAliveInterval 5\nHost staging-eu\n  HostName 51.15.204.7\n  User deploy\n  Port 2222\nHost pi pi-garage\n  User pi\n";
        assert_eq!(
            suggestions(cfg),
            [
                ("staging-eu".into(), "deploy@51.15.204.7 · port 2222".into()),
                ("pi".into(), "pi@pi".into()),
                ("pi-garage".into(), "pi@pi-garage".into()),
            ]
        );
    }

    #[test]
    fn ids_from_hosts() {
        assert_eq!(id_for("mike@gpu-box.ts.net"), "gpu-box.ts.net");
        assert_eq!(id_for("staging-eu"), "staging-eu");
    }
}
