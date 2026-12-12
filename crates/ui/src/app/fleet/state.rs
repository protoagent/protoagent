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
    /// Tab / Esc in the Projects dialog: to the add/create step and back
    ProjectsCreateStep(bool),
    ProjectMode(bool),
    ProjectNode(NodeId),
    ProjectParent(String),
    ProjectBrowseParent,
    ProjectParentPicked(Result<String, String>),
    ProjectRemoteBrowse(String),
    ProjectRemoteListed(NodeId, Result<protoagent_protocol::DirListing, String>),
    ProjectRemoteClose,
    ProjectRemotePickParent(String),
    ProjectRemoteOpenFolder(String),
    ProjectName(String),
    ProjectDesc(String),
    ProjectInitGit(bool),
    ProjectCreateSubmit,
    ProjectCreateResult(Result<ProjectKey, String>),
    /// ↑↓ in a dialog
    Move(i32),
    /// Enter in a dialog
    Enter,
    DialogClose,
    /// a pane's tunnel came back: (session, bytes of output skipped)
    Restored(SessionKey, u64),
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

/// State of the inline remote directory browser inside step 2 of `Dialog::Projects`.
#[derive(Debug, Clone, Default)]
pub struct RemoteBrowser {
    pub loading: bool,
    pub path: String,
    pub parent: Option<String>,
    pub dirs: Vec<String>,
    pub error: Option<String>,
}

/// State of step 2 (Add / Create project) inside `Dialog::Projects`.
#[derive(Debug, Clone, Default)]
pub struct NewProjectForm {
    pub node: NodeId,
    /// false = open an existing folder on `node`; true = create `parent/name`
    pub create_new: bool,
    pub parent: String,
    pub name: String,
    pub desc: String,
    pub init_git: bool,
    pub browser: Option<RemoteBrowser>,
    pub error: Option<String>,
}

/// One row of the new-session setup step: its title, the options with what each one sends,
/// and which one is on.
pub struct SetupRow {
    pub title: &'static str,
    pub opts: Vec<(String, Msg)>,
    pub cur: usize,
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

/// The fleet's part of the window.
#[derive(Default)]
pub struct FleetUi {
    pub fleet: fleet::Fleet,
    pub dialog: Option<Dialog>,
    /// the node screen's `⋯` menu is open
    pub menu: bool,
    /// bottom-right note and the ticks it has left
    pub toast: Option<(String, u8)>,
}

pub const ADD_INPUT: &str = "add-node-host";
pub const LOOK_INPUT: &str = "node-look-label";
pub const NEW_INPUT: &str = "new-session-filter";
pub const PROJECTS_INPUT: &str = "projects-filter";
pub const PROJECT_NAME_INPUT: &str = "project-name";
/// a toast stays this many ticks (2 s each, 10 s in the background)
pub(super) const TOAST_TICKS: u8 = 3;
