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

/// A pull request tab key: node, GitHub owner/repo, and PR number.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PrKey {
    pub node: NodeId,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PrKey {
    /// Parses a GitHub PR URL (`https://github.com/owner/repo/pull/N`) into a [`PrKey`].
    pub fn from_url(node: NodeId, url: &str) -> Option<Self> {
        match protoagent_core::github::Target::from_url(url)? {
            protoagent_core::github::Target::Pr {
                owner,
                repo,
                number,
            } => Some(Self {
                node,
                owner,
                repo,
                number,
            }),
            _ => None,
        }
    }

    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }

    pub fn tab_id(&self) -> String {
        format!(
            "{PR_TAB_PREFIX}{}/{}#{}",
            self.owner, self.repo, self.number
        )
    }

    pub fn short_label(&self) -> String {
        format!("PR #{}", self.number)
    }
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

    /// A PR viewer workspace tab: a tab without a terminal. Many PRs can be open at once.
    pub fn pr(key: &PrKey) -> Self {
        SessionKey {
            node: key.node.clone(),
            id: key.tab_id(),
        }
    }

    /// This key is a PR viewer tab (`pr`).
    pub fn is_pr(&self) -> bool {
        self.id.starts_with(PR_TAB_PREFIX)
    }

    /// Any non-terminal workspace tool tab (`Files`, PR viewer, `Settings`, project `Config`,
    /// `Project`, or pipeline `Run`).
    pub fn is_tool_tab(&self) -> bool {
        self.is_files()
            || self.is_pr()
            || self.is_settings()
            || self.is_config()
            || self.is_project()
            || self.is_run()
    }

    /// The app settings workspace tab (`:settings`).
    pub fn settings() -> Self {
        Self::local(SETTINGS_TAB)
    }

    /// This key is the app settings tab (`:settings`).
    pub fn is_settings(&self) -> bool {
        self.id == SETTINGS_TAB && self.node.is_local()
    }

    /// A project's `Config` workspace tab (`:config:<path>`).
    pub fn config(project: &ProjectKey) -> Self {
        SessionKey {
            node: project.node.clone(),
            id: format!("{CONFIG_TAB_PREFIX}{}", project.path),
        }
    }

    /// This key is a project `Config` tab (`:config:<path>`).
    pub fn is_config(&self) -> bool {
        self.id.starts_with(CONFIG_TAB_PREFIX)
    }

    /// Extracts the [`ProjectKey`] if this is a project `Config` tab.
    pub fn config_project(&self) -> Option<ProjectKey> {
        let path = self.id.strip_prefix(CONFIG_TAB_PREFIX)?;
        Some(ProjectKey {
            node: self.node.clone(),
            path: path.to_string(),
        })
    }

    /// A project's workspace tab (`:project:<path>`).
    pub fn project(project: &ProjectKey) -> Self {
        SessionKey {
            node: project.node.clone(),
            id: format!("{PROJECT_TAB_PREFIX}{}", project.path),
        }
    }

    /// This key is a project workspace tab (`:project:<path>`).
    pub fn is_project(&self) -> bool {
        self.id.starts_with(PROJECT_TAB_PREFIX)
    }

    /// Extracts the [`ProjectKey`] if this is a project workspace tab.
    pub fn project_key(&self) -> Option<ProjectKey> {
        let path = self.id.strip_prefix(PROJECT_TAB_PREFIX)?;
        Some(ProjectKey {
            node: self.node.clone(),
            path: path.to_string(),
        })
    }

    /// A pipeline run's workspace tab (`:run:<run_id>::<path>`).
    pub fn run(project: &ProjectKey, run_id: &str) -> Self {
        SessionKey {
            node: project.node.clone(),
            id: format!("{RUN_TAB_PREFIX}{run_id}::{}", project.path),
        }
    }

    /// This key is a pipeline run workspace tab (`:run:<run_id>::<path>`).
    pub fn is_run(&self) -> bool {
        self.id.starts_with(RUN_TAB_PREFIX)
    }

    /// Extracts `(ProjectKey, run_id)` if this is a pipeline run workspace tab.
    pub fn run_key(&self) -> Option<(ProjectKey, String)> {
        let rest = self.id.strip_prefix(RUN_TAB_PREFIX)?;
        let (run_id, path) = rest.split_once("::")?;
        Some((
            ProjectKey {
                node: self.node.clone(),
                path: path.to_string(),
            },
            run_id.to_string(),
        ))
    }

    /// Extracts the [`PrKey`] if this is a PR viewer tab.
    pub fn pr_key(&self) -> Option<PrKey> {
        let rest = self.id.strip_prefix(PR_TAB_PREFIX)?;
        let (repo_part, num_str) = rest.rsplit_once('#')?;
        let (owner, repo) = repo_part.split_once('/')?;
        let number = num_str.parse().ok()?;
        Some(PrKey {
            node: self.node.clone(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        })
    }
}

/// The id of the file browser's tab; no agent session id starts with `:`.
pub const FILES_TAB: &str = ":files";

/// Prefix for PR viewer workspace tabs (`:pr:<owner>/<repo>#<number>`).
pub const PR_TAB_PREFIX: &str = ":pr:";

/// The id of the app settings workspace tab.
pub const SETTINGS_TAB: &str = ":settings";

/// Prefix for project Config workspace tabs (`:config:<project-path>`).
pub const CONFIG_TAB_PREFIX: &str = ":config:";

/// Prefix for project workspace tabs (`:project:<project-path>`).
pub const PROJECT_TAB_PREFIX: &str = ":project:";

/// Prefix for pipeline run workspace tabs (`:run:<run_id>::<project-path>`).
pub const RUN_TAB_PREFIX: &str = ":run:";
