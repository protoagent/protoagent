//! Fleet state and messages: node load, `FleetMsg`, the dialogs and their input ids.

use super::*;

/// One node's sessions for the halt popover and the node screen (`App::node_load`).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeLoad {
    /// the daemon answers: the rest is its last answer, not a guess
    pub reachable: bool,
    /// all work halted there (`Request::Halt`)
    pub halted: bool,
    pub running: usize,
    /// sessions per agent, most first, then by name
    pub agents: Vec<(String, usize)>,
}

impl NodeLoad {
    /// "3 running · 10 claude · 2 shell".
    pub fn summary(&self) -> String {
        std::iter::once(format!("{} running", self.running))
            .chain(self.agents.iter().map(|(a, n)| format!("{n} {a}")))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// Sessions per agent, most first, then by name.
pub fn count_agents<'a>(agents: impl Iterator<Item = &'a str>) -> Vec<(String, usize)> {
    let mut n = std::collections::BTreeMap::<&str, usize>::new();
    for a in agents {
        *n.entry(a).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = n.into_iter().map(|(a, c)| (a.to_string(), c)).collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1)); // stable: ties keep the map's name order
    v
}

#[derive(Debug, Clone)]
pub enum FleetMsg {
    /// a node's poll: latency and machine, or why it failed
    Polled(NodeId, Result<(u64, Option<Machine>), String>),
    /// the node screen
    Open(NodeId),
    /// open the node screen directly on a specific tab
    OpenTab(NodeId, crate::NodeTab),
    /// switch tab on the current node screen
    NodeTab(crate::NodeTab),
    /// select which CLI client is shown on the Node `Agents` tab
    SelectAgentClient(String),
    /// filter sections shown for the selected CLI client on the Node `Agents` tab
    SelectAgentFilter(NodeClientFilter),
    /// re-probe PATH binaries and re-scan user (~) configs on a node
    RefreshNodeConfig(NodeId),
    /// result of `Request::NodeConfig` (`Ok(None)` = older daemon without `cap::NODE_CONFIG`)
    NodeConfigLoaded(
        NodeId,
        Result<Option<protoagent_core::project_config::NodeAgentConfig>, String>,
    ),
    /// fold or unfold a node's projects in the rail
    Fold(NodeId),
    /// Retry now / Test again / Reconnect tunnel
    Retry(NodeId),
    Menu(bool),
    /// `ssh <host>` in a terminal window
    Shell(String),
    /// a `shell` session in the node's general project, in our terminal
    ShellSession(NodeId),
    RestartDaemon(NodeId),
    /// the remove dialog
    Remove(NodeId),
    RemoveConfirm(NodeId),
    /// the name-and-icon dialog of a remote node
    LookOpen(NodeId),
    LookLabel(String),
    LookIcon(String),
    LookSave,
    AddOpen,
    AddHost(String),
    AddName(String),
    AddPick(usize),
    AddTest,
    AddStep(u64, Step, Result<String, String>),
    AddDone(u64, Box<Result<Node, NodeState>>),
    AddSave,
    NewOpen,
    NewFilter(String),
    NewPick(usize),
    NewPickNode(NodeId),
    NewCycleNode(i32),
    NewPickIndex(usize),
    NewCycleModel,
    NewToggleWorktree,
    NewAttachClipboard,
    NewStart,
    /// Tab / Esc in the new-session dialog: to the setup step and back
    NewSetup(bool),
    /// ←→ on the new-session setup step: the focused row's next or previous option
    NewCycle(i32),
    /// Open the two-step Projects dialog (list / browse / create)
    ProjectsOpen,
    /// Open step 2 (New project) directly for a specific node (from the Node screen)
    ProjectsOpenForNode(NodeId),
    ProjectsFilter(String),
    ProjectsPick(usize),
    ProjectsOpenSelected,
    /// Open the native folder picker from the Projects dialog
    ProjectsBrowse,
    /// Tab / Esc in the Projects dialog: to the add project step and back
    ProjectsCreateStep(bool),
    ProjectNode(NodeId),
    ProjectParent(String),
    ProjectPathSubmit,
    ProjectRemoteBrowse(String),
    ProjectRemoteListed(NodeId, u64, Result<protoagent_protocol::DirListing, String>),
    ProjectNewFolderToggle(bool),
    ProjectNewFolderName(String),
    ProjectNewFolderCreate,
    ProjectNewFolderCreated(NodeId, u64, Result<String, String>),
    ProjectCreateSubmit,
    ProjectCreateResult(Result<ProjectKey, String>),
    /// ↑↓ in a dialog
    Move(i32),
    /// Enter in a dialog
    Enter,
    DialogClose,
    /// a pane's tunnel came back: (session, bytes of output skipped)
    Restored(SessionKey, u64),
    /// background `nodes.json` stat/read result
    NodesSynced(Option<fleet::NodesFileSnapshot>),
    ToastClose,
}

/// What a fleet dialog holds.
#[derive(Debug, Clone)]
pub enum Dialog {
    Add(AddNode),
    Remove(NodeId),
    /// a remote node's display name and icon, as typed
    Look {
        id: NodeId,
        label: String,
        icon: String,
    },
    /// `setup`: the second step is open, with its focused row (`App::setup_rows`)
    NewSession {
        filter: String,
        sel: usize,
        setup: Option<usize>,
    },
    /// Two-step Projects dialog: list/manage existing projects, or create a new one
    Projects {
        filter: String,
        sel: usize,
        create: Option<NewProjectForm>,
    },
}

/// State of the unified local/remote folder browser inside step 2 of `Dialog::Projects`.
#[derive(Debug, Clone, Default)]
pub struct FolderBrowser {
    pub loading: bool,
    pub path: String,
    pub parent: Option<String>,
    pub dirs: Vec<String>,
    pub project_dirs: Vec<String>,
    pub error: Option<String>,
}

/// State of step 2 (Add project) inside `Dialog::Projects`.
#[derive(Debug, Clone, Default)]
pub struct NewProjectForm {
    pub node: NodeId,
    pub path_input: String,
    pub browser: FolderBrowser,
    /// When `Some`, the inline "+ New folder" input bar is open with this text.
    pub new_folder: Option<String>,
    /// Generation counter for in-flight directory listing / creation requests.
    pub gen: u64,
    pub error: Option<String>,
}

/// One row of the new-session setup step: its title, the options with what each one sends,
/// and which one is on.
pub struct SetupRow {
    pub title: &'static str,
    pub opts: Vec<(String, Msg)>,
    pub cur: usize,
}

/// Tokens extracted from the new-session omni-input query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedNewQuery {
    pub node: Option<NodeId>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub worktree: bool,
    pub terms: Vec<String>,
}

/// The agents of the new-session dialog, in this order; others follow by name.
pub(super) const AGENT_ORDER: [&str; 5] = ["claude", "agy", "codex", "opencode", "shell"];

#[derive(Debug, Clone, Default)]
pub struct AddNode {
    pub host: String,
    /// the node id typed by the user; empty: derived from the host
    pub name: String,
    /// `~/.ssh/config` hosts: (alias, "user@host · port N")
    pub suggestions: Vec<(String, String)>,
    pub sel: Option<usize>,
    /// the check in flight; answers of an older one are dropped
    pub gen: u64,
    pub testing: bool,
    pub steps: Vec<(Step, Result<String, String>)>,
    pub result: Option<Result<Node, NodeState>>,
}

impl AddNode {
    /// The id the node is saved under.
    pub fn id(&self) -> String {
        match self.name.trim() {
            "" => fleet::id_for(&self.host),
            n => n.to_string(),
        }
    }
}

/// A row of the new-session dialog: a project on a node.
pub struct Where {
    pub project: ProjectKey,
    pub name: String,
    pub host: String,
    pub live: bool,
}

/// Section filter shown inside the selected client on the Node `Agents` tab (Variant C2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NodeClientFilter {
    #[default]
    All,
    Instructions,
    Skills,
    Hooks,
    SettingsMcp,
}

/// Per-node fetch status of `Request::NodeConfig`.
#[derive(Debug, Clone)]
pub enum NodeConfigStatus {
    Loading,
    Loaded(Box<protoagent_core::project_config::NodeAgentConfig>),
    /// Daemon on this node predates `cap::NODE_CONFIG`.
    OldDaemon,
    Error(String),
}

/// The fleet's part of the window.
#[derive(Default)]
pub struct FleetUi {
    pub fleet: fleet::Fleet,
    pub dialog: Option<Dialog>,
    /// the node screen's `⋯` menu is open
    pub menu: bool,
    /// active tab on `Screen::Node`
    pub node_tab: crate::NodeTab,
    /// selected client id on the Node `Agents` tab (empty = default first client)
    pub node_client: String,
    /// section filter on the Node `Agents` tab
    pub node_filter: NodeClientFilter,
    /// cached `Request::NodeConfig` results per node
    pub node_configs: std::collections::HashMap<NodeId, NodeConfigStatus>,
    /// nodes with an in-flight `Request::NodeConfig` RPC
    pub node_config_busy: std::collections::HashSet<NodeId>,
    /// bottom-right note and the ticks it has left
    pub toast: Option<(String, u8)>,
    /// a background `nodes.json` probe is in flight
    pub sync_busy: bool,
    /// another probe was requested while one was in flight
    pub sync_pending: bool,
}

pub const ADD_INPUT: &str = "add-node-host";
pub const LOOK_INPUT: &str = "node-look-label";
pub const NEW_INPUT: &str = "new-session-filter";
pub const PROJECTS_INPUT: &str = "projects-filter";
pub const PROJECT_NAME_INPUT: &str = "project-name";
pub const PROJECT_NEW_FOLDER_INPUT: &str = "project-new-folder";
/// a toast stays this many ticks (2 s each, 10 s in the background)
pub(super) const TOAST_TICKS: u8 = 3;
