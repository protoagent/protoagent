//! Remote nodes this machine knows: `~/.protoagent/nodes.json`, the client's side of pairing.
//!
//! Holds addresses and pinned TLS fingerprints only. Nothing here connects anywhere, and
//! private keys or tokens never go in this file. A pin is never replaced in place: re-pairing
//! needs an explicit `remove` first, so a changed certificate cannot slip in through `add`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;
/// The always-present local node of PLAN §3.10; a remote one cannot take its name.
const LOCAL: &str = "local";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// Stable name, later `--node <id>`.
    pub id: String,
    /// DNS name or IP, IPv6 without brackets.
    pub host: String,
    pub port: u16,
    /// SHA-256 of the node's certificate: 64 lowercase hex digits.
    pub fingerprint: String,
}

#[derive(Serialize, Deserialize)]
struct NodesFile {
    version: u32,
    nodes: Vec<Node>,
}

/// Lowercase 64-hex form of a SHA-256 fingerprint; also takes the `AB:CD:…` form tools print.
pub fn normalize_fingerprint(s: &str) -> Result<String> {
    let hex: String = s
        .trim()
        .chars()
        .filter(|c| *c != ':')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("not a SHA-256 fingerprint: {s:?}");
    }
    Ok(hex)
}

fn validate(n: &Node) -> Result<()> {
    let id_ok = (1..=64).contains(&n.id.len())
        && n.id != LOCAL
        && !n.id.starts_with(['-', '.'])
        && n.id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if !id_ok {
        bail!("bad node id {:?}", n.id);
    }
    let host_ok = (1..=253).contains(&n.host.len())
        && !n.host.starts_with('-')
        && n.host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b));
    if !host_ok {
        bail!("bad node host {:?}", n.host);
    }
    if n.port == 0 {
        bail!("bad node port 0");
    }
    if normalize_fingerprint(&n.fingerprint)? != n.fingerprint {
        bail!("fingerprint of node {:?} is not normalized", n.id);
    }
    Ok(())
}

/// Known nodes. A damaged file goes aside (`nodes.json.bad`) and reads as empty. A newer
/// version or an invalid entry is an error and leaves the file alone: connecting must not go
/// ahead on a pin that was not understood.
pub fn list() -> Result<Vec<Node>> {
    let path = crate::paths::nodes_file();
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

fn write(nodes: Vec<Node>) -> Result<()> {
    let file = NodesFile {
        version: VERSION,
        nodes,
    };
    crate::paths::atomic_write(
        &crate::paths::nodes_file(),
        &serde_json::to_vec_pretty(&file)?,
    )
}

/// Exclusive flock for read-modify-write; released when the file drops. The UI and CLI both write.
fn lock() -> Result<std::fs::File> {
    crate::paths::ensure_home()?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(crate::paths::home().join("nodes.lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Adds a node. An id or address already present is refused, whatever its fingerprint.
pub fn add(mut node: Node) -> Result<()> {
    node.fingerprint = normalize_fingerprint(&node.fingerprint)?;
    validate(&node)?;
    let _lock = lock()?;
    let mut nodes = list()?;
    if let Some(old) = nodes
        .iter()
        .find(|n| n.id == node.id || (n.host == node.host && n.port == node.port))
    {
        bail!("node {:?} already exists; remove it first", old.id);
    }
    nodes.push(node);
    write(nodes)
}

/// Forgets a node; `false` if it was not known.
pub fn remove(id: &str) -> Result<bool> {
    let _lock = lock()?;
    let mut nodes = list()?;
    let before = nodes.len();
    nodes.retain(|n| n.id != id);
    if nodes.len() == before {
        return Ok(false);
    }
    write(nodes)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_forms() {
        let colons = vec!["AB"; 32].join(":");
        assert_eq!(normalize_fingerprint(&colons).unwrap(), "ab".repeat(32));
        assert!(normalize_fingerprint("ab").is_err());
        assert!(normalize_fingerprint(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn rejects_bad_fields() {
        let ok = Node {
            id: "gpu-box".into(),
            host: "fd7a::1".into(),
            port: 7601,
            fingerprint: "ab".repeat(32),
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
        let n = Node {
            port: 0,
            ..ok.clone()
        };
        assert!(validate(&n).is_err());
        let n = Node {
            fingerprint: "AB".repeat(32),
            ..ok
        };
        assert!(validate(&n).is_err());
    }
}
