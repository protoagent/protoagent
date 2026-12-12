//! Typed keys of what the UI addresses. Several nodes (daemons) can share a project path or a
//! session id, so the window keys its state by node too; bare `String`s also swap silently in
//! a `(path, id)` pair; remote nodes come from `nodes.json`.

use protoagent_core::client::nodes;

/// A node: `Node::id` of `nodes.json`, or `local` for this machine's daemon.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(String);

impl NodeId {
    pub fn local() -> Self {
        NodeId(nodes::LOCAL.to_string())
    }

    pub fn is_local(&self) -> bool {
        self.0 == nodes::LOCAL
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A node by its `nodes.json` id.
    pub fn new(id: &str) -> Self {
        NodeId(id.to_string())
    }
}

/// The local node: what a project or card read before the fleet belonged to.
impl Default for NodeId {
    fn default() -> Self {
        Self::local()
    }
}

impl std::fmt::Display for NodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A project: its canonical path on its node.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProjectKey {
    pub node: NodeId,
    pub path: String,
}

impl ProjectKey {
    pub fn local(path: impl Into<String>) -> Self {
        ProjectKey {
            node: NodeId::local(),
            path: path.into(),
        }
    }

    /// A session of this project's node.
    pub fn session(&self, id: impl Into<String>) -> SessionKey {
        SessionKey {
            node: self.node.clone(),
            id: id.into(),
        }
    }
}

/// A session (assignment): its id, unique within its node's daemon.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionKey {
    pub node: NodeId,
    pub id: String,
}

impl SessionKey {
    pub fn local(id: impl Into<String>) -> Self {
        SessionKey {
            node: NodeId::local(),
            id: id.into(),
        }
    }

    /// The file browser's workspace tab: a tab without a terminal. One per window set; the
    /// node it lists is `FilesUi::node`.
    pub fn files() -> Self {
        Self::local(FILES_TAB)
    }

    /// This key is the file browser's tab (`files`).
    pub fn is_files(&self) -> bool {
        self.id == FILES_TAB && self.node.is_local()
    }
}

/// The id of the file browser's tab; no agent session id starts with `:`.
pub const FILES_TAB: &str = ":files";
