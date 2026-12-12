//! The fleet (M6 stage 5, docs/ui/FLEET-DESIGN.md): `nodes.json` and the tunnel states on
//! every tick, a poll of the node screen's facts, the node actions and the add-node /
//! remove / new-session dialogs. A node's projects, sessions and GitHub come through
//! `App::nodes` like the local node's (`app/daemon.rs`, `app/gh.rs`).

use crate::fleet::{self, Remote};
use crate::*;
use protoagent_core::client::nodes::{self, Node, NodeState, Step};
use protoagent_protocol::Machine;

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
const AGENT_ORDER: [&str; 5] = ["claude", "agy", "codex", "opencode", "shell"];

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
const TOAST_TICKS: u8 = 3;

impl App {
    /// Show the node level in the rail: only once a remote node exists (decision 1).
    pub fn has_fleet(&self) -> bool {
        !self.fl.fleet.nodes.is_empty()
    }

    /// Is `node` reachable now (this machine: its daemon answers)?
    pub fn node_live(&self, node: &NodeId) -> bool {
        match node.is_local() {
            true => self.local().ok,
            false => self.fl.fleet.live(node),
        }
    }

    /// The host shown for `node`: this machine's name, a node's id.
    pub fn node_host(&self, node: &NodeId) -> String {
        let (label, _) = self.node_look(node);
        match (label.is_empty(), node.is_local()) {
            (false, _) => label.to_string(),
            (true, true) => fleet::hostname(),
            (true, false) => node.to_string(),
        }
    }

    /// The name and icon key the owner gave `node`; empty when none (or the node is unknown).
    pub fn node_look(&self, node: &NodeId) -> (&str, &str) {
        if node.is_local() {
            let l = &self.fl.fleet.local;
            return (&l.label, &l.icon);
        }
        self.fl
            .fleet
            .get(node)
            .map_or(("", ""), |v| (&v.node.label, &v.node.icon))
    }

    /// What `ssh` gets for `node`.
    pub fn node_target(&self, node: &NodeId) -> String {
        self.fl
            .fleet
            .get(node)
            .map_or_else(|| "this machine".into(), |v| v.node.host.clone())
    }

    /// The node's sessions as every fleet view shows them: mode, running count, agents.
    pub fn node_load(&self, id: &NodeId) -> NodeLoad {
        let node = self.nodes.get(id);
        let reachable = node.is_some_and(|n| n.ok);
        let cards = node.map(|n| n.home.cards.as_slice()).unwrap_or_default();
        NodeLoad {
            reachable,
            halted: self.node_halted(id),
            // the rail footer's count: the daemon's per-project tally
            running: if reachable {
                cards.iter().map(|c| c.running).sum()
            } else {
                0
            },
            agents: count_agents(
                (cards.iter()).flat_map(|c| c.assignments.iter().map(|a| a.agent.as_str())),
            ),
        }
    }

    /// The node ids in rail order: this machine, then `nodes.json`.
    pub fn node_ids(&self) -> Vec<NodeId> {
        std::iter::once(NodeId::local())
            .chain(self.fl.fleet.nodes.iter().map(Remote::id))
            .collect()
    }

    /// Every tick: follow `nodes.json` and the tunnels, poll the connected nodes.
    pub(crate) fn fleet_tick(&mut self) -> Task<Msg> {
        let sync = self.fl.fleet.sync();
        for id in sync.added {
            self.nodes.entry(id).or_default();
        }
        for id in &sync.removed {
            // its projects and panes leave the window; nothing on the node changes
            self.nodes.remove(id);
            self.states.retain(|k, _| k.node != *id);
            if self.screen == Screen::Node(id.clone()) {
                self.screen = Screen::Home;
            }
        }
        for (id, before, now) in sync.changed {
            self.node_changed(&id, &before, &now);
        }
        if let Some((_, n)) = &mut self.fl.toast {
            match n.checked_sub(1) {
                Some(left) => *n = left,
                None => self.fl.toast = None,
            }
        }
        let mut tasks = Vec::new();
        for v in &mut self.fl.fleet.nodes {
            if !v.live() || v.busy {
                continue;
            }
            v.busy = true;
            let (id, d) = (v.id(), Daemon::for_node(&v.id()));
            tasks.push(perform(
                move || fleet::poll(&d).map_err(|e| format!("{e:#}")),
                move |r| Msg::Fleet(FleetMsg::Polled(id, r)),
            ));
        }
        if self.screen == Screen::Node(NodeId::local()) {
            let d = Daemon::local();
            tasks.push(perform(
                move || fleet::poll(&d).map_err(|e| format!("{e:#}")),
                |r| Msg::Fleet(FleetMsg::Polled(NodeId::local(), r)),
            ));
        }
        Task::batch(tasks)
    }

    /// A node went away or came back: an event, and one notification when it took waiting
    /// sessions with it (they leave `needs_me`, so the header no longer counts them).
    fn node_changed(&mut self, id: &NodeId, before: &NodeState, now: &NodeState) {
        let up = *now == NodeState::Connected;
        if *before == NodeState::Connected && !up {
            let waiting = self
                .node(id)
                .sessions
                .iter()
                .filter(|s| !s.waiting_since.is_empty())
                .count();
            let text = format!("{id} is {}: {}", now.word(), now.detail());
            self.push_event(&text, None);
            if waiting > 0 && self.prefs.notify {
                protoagent_sys::notify(&format!(
                    "{id} is {} · {waiting} waiting session{} cannot be answered until it is back",
                    now.word(),
                    if waiting == 1 { "" } else { "s" }
                ));
            }
        } else if up {
            self.push_event(&format!("{id} connected"), None);
        }
    }

    pub(crate) fn handle_fleet(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
            FleetMsg::Polled(id, r) => {
                if id.is_local() {
                    self.fl.fleet.local_machine = r.ok().and_then(|(_, m)| m);
                } else if let Some(v) = self.fl.fleet.get_mut(&id) {
                    v.busy = false;
                    // Err: the tunnel dropped mid-poll; its state says so, the last data stays
                    if let Ok((ms, m)) = r {
                        v.latency_ms = ms;
                        v.machine = m;
                        v.seen = data::now_secs();
                    }
                }
            }
            FleetMsg::Fold(id) => {
                if !self.rail.folded_nodes.remove(&id) {
                    self.rail.folded_nodes.insert(id);
                }
            }
            FleetMsg::Open(id) => {
                self.fl.menu = false;
                self.queue.overlay = Overlay::Closed;
                self.screen = Screen::Node(id);
            }
            FleetMsg::Retry(id) => {
                self.fl.menu = false;
                if let Some(t) = crate::daemon::tunnel(&id) {
                    t.retry_now();
                }
            }
            FleetMsg::Menu(open) => self.fl.menu = open,
            FleetMsg::Shell(host) => {
                self.fl.menu = false;
                if let Err(e) = fleet::open_shell(&host) {
                    self.push_event(&format!("{e:#}"), None);
                }
            }
            FleetMsg::ShellSession(id) => {
                self.fl.menu = false;
                let general = self
                    .nodes
                    .get(&id)
                    .and_then(|n| n.home.cards.iter().find(|c| c.general));
                let Some(c) = general else {
                    self.push_event(&format!("{id}: no home project to open a shell in"), None);
                    return Task::none();
                };
                return Task::done(Msg::Session(SessionMsg::NewAdhoc {
                    project: c.key(),
                    agent: "shell".into(),
                }));
            }
            FleetMsg::RestartDaemon(id) => {
                self.fl.menu = false;
                if id.is_local() {
                    return Task::done(Msg::Daemon(DaemonMsg::Restart));
                }
                self.push_event(
                    &format!("restarting the daemon on {id}… sessions pause, then resume"),
                    None,
                );
                let d = Daemon::for_node(&id);
                return perform(
                    move || {
                        d.restart()
                            .map(|_| format!("daemon on {} restarted; sessions resume", d.node()))
                    },
                    |r| done(r, None),
                );
            }
            FleetMsg::Remove(id) => {
                self.fl.menu = false;
                self.fl.dialog = Some(Dialog::Remove(id));
            }
            FleetMsg::RemoveConfirm(id) => {
                self.fl.dialog = None;
                match nodes::remove(crate::home(), id.as_str()) {
                    Ok(_) => {
                        self.push_event(&format!("removed node {id}; nothing on it changed"), None);
                        return self.fleet_tick();
                    }
                    Err(e) => self.push_event(&format!("remove node: {e:#}"), None),
                }
            }
            FleetMsg::LookOpen(id) => {
                self.fl.menu = false;
                let (label, icon) = self.node_look(&id);
                let (label, icon) = (label.to_string(), icon.to_string());
                self.fl.dialog = Some(Dialog::Look { id, label, icon });
                return iced::widget::operation::focus(LOOK_INPUT);
            }
            FleetMsg::LookLabel(s) => {
                if let Some(Dialog::Look { label, .. }) = &mut self.fl.dialog {
                    *label = s;
                }
            }
            FleetMsg::LookIcon(s) => {
                if let Some(Dialog::Look { icon, .. }) = &mut self.fl.dialog {
                    *icon = s;
                }
            }
            FleetMsg::LookSave => {
                let Some(Dialog::Look { id, label, icon }) = self.fl.dialog.take() else {
                    return Task::none();
                };
                if let Err(e) = nodes::set_look(crate::home(), id.as_str(), &label, &icon) {
                    self.push_event(&format!("node {id}: {e:#}"), None);
                }
                return self.fleet_tick();
            }
            FleetMsg::AddOpen => {
                self.palette.close();
                let suggestions = fleet::ssh_config_hosts();
                let sel = suggestions.iter().position(|(h, _)| !self.is_node(h));
                self.fl.dialog = Some(Dialog::Add(AddNode {
                    host: sel.map(|i| suggestions[i].0.clone()).unwrap_or_default(),
                    suggestions,
                    sel,
                    ..Default::default()
                }));
                return iced::widget::operation::focus(ADD_INPUT);
            }
            FleetMsg::AddHost(h) => {
                if let Some(Dialog::Add(a)) = &mut self.fl.dialog {
                    // a pasted `ssh user@host` would reach ssh as the user `ssh user`
                    let h = h.trim();
                    a.host = h.strip_prefix("ssh ").unwrap_or(h).trim_start().to_string();
                    a.sel = a.suggestions.iter().position(|(x, _)| *x == a.host);
                    a.result = None;
                    a.steps.clear();
                    a.testing = false;
                }
            }
            FleetMsg::AddName(n) => {
                if let Some(Dialog::Add(a)) = &mut self.fl.dialog {
                    a.name = n;
                }
            }
            FleetMsg::AddPick(i) => {
                let pick = match &self.fl.dialog {
                    Some(Dialog::Add(a)) => a.suggestions.get(i).map(|s| s.0.clone()),
                    _ => None,
                };
                if let Some(h) = pick.filter(|h| !self.is_node(h)) {
                    return self.handle_fleet(FleetMsg::AddHost(h));
                }
            }
            FleetMsg::AddTest => {
                let Some(Dialog::Add(a)) = &mut self.fl.dialog else {
                    return Task::none();
                };
                if a.host.is_empty() || a.testing {
                    return Task::none();
                }
                a.gen += 1;
                a.testing = true;
                a.steps.clear();
                a.result = None;
                return run_check(a.gen, a.id(), a.host.clone());
            }
            FleetMsg::AddStep(gen, step, r) => {
                if let Some(Dialog::Add(a)) = &mut self.fl.dialog {
                    if a.gen == gen {
                        a.steps.push((step, r));
                    }
                }
            }
            FleetMsg::AddDone(gen, r) => {
                if let Some(Dialog::Add(a)) = &mut self.fl.dialog {
                    if a.gen == gen {
                        a.testing = false;
                        a.result = Some(*r);
                    }
                }
            }
            FleetMsg::AddSave => {
                let Some(Dialog::Add(a)) = &self.fl.dialog else {
                    return Task::none();
                };
                let (Some(Ok(node)), None) = (&a.result, self.add_id_problem(a)) else {
                    return Task::none();
                };
                // the check ran under the id of that moment; the name may have changed since
                let node = Node {
                    id: a.id(),
                    ..node.clone()
                };
                let id = NodeId::new(&node.id);
                match nodes::add(crate::home(), node) {
                    Ok(()) => {
                        self.fl.dialog = None;
                        self.push_event(&format!("added node {id}"), None);
                        self.screen = Screen::Node(id);
                        return self.fleet_tick();
                    }
                    Err(e) => self.push_event(&format!("add node: {e:#}"), None),
                }
            }
            FleetMsg::NewOpen => {
                self.palette.close();
                let cur = self.current_project();
                let sel = self
                    .new_session_rows("")
                    .iter()
                    .position(|w| Some(&w.project) == cur.as_ref())
                    .unwrap_or(0);
                self.fl.dialog = Some(Dialog::NewSession {
                    filter: String::new(),
                    sel,
                    setup: None,
                });
                return iced::widget::operation::focus(NEW_INPUT);
            }
            FleetMsg::NewFilter(f) => {
                if let (Some(a), _) = self.split_new_query(&f) {
                    self.new_agent = a;
                }
                if let Some(Dialog::NewSession { filter, sel, .. }) = &mut self.fl.dialog {
                    *filter = f;
                    *sel = 0;
                }
            }
            FleetMsg::NewPick(i) => {
                if let Some(Dialog::NewSession { sel, .. }) = &mut self.fl.dialog {
                    *sel = i;
                }
            }
            FleetMsg::NewStart => {
                let Some(Dialog::NewSession { filter, sel, .. }) = &self.fl.dialog else {
                    return Task::none();
                };
                let rows = self.new_session_rows(filter);
                let Some(w) = rows.get(*sel).filter(|w| w.live) else {
                    return Task::none();
                };
                let msg = Msg::Session(SessionMsg::NewAdhoc {
                    project: w.project.clone(),
                    agent: self.new_agent.clone(),
                });
                self.fl.dialog = None;
                return Task::done(msg);
            }
            FleetMsg::NewSetup(open) => {
                let live = self.new_session_pick().is_some();
                if let Some(Dialog::NewSession { setup, .. }) = &mut self.fl.dialog {
                    match (open, setup.is_some()) {
                        (true, false) if live => *setup = Some(0),
                        (false, true) => {
                            *setup = None;
                            return iced::widget::operation::focus(NEW_INPUT);
                        }
                        (false, false) => self.fl.dialog = None,
                        _ => {}
                    }
                }
            }
            FleetMsg::NewCycle(d) => {
                let Some(Dialog::NewSession {
                    setup: Some(at), ..
                }) = self.fl.dialog
                else {
                    return Task::none();
                };
                let mut rows = self.setup_rows();
                // a narrower agent picked with the mouse leaves `at` past its rows
                let at = at.min(rows.len() - 1);
                if let Some(row) = rows.get_mut(at) {
                    let to = (row.cur as i32 + d).clamp(0, row.opts.len() as i32 - 1) as usize;
                    if to != row.cur {
                        let msg = row.opts.swap_remove(to).1;
                        return Task::done(msg);
                    }
                }
            }
            FleetMsg::ProjectsOpen => {
                self.palette.close();
                self.modal = None;
                let cur = self.current_project();
                let sel = self
                    .project_dialog_rows("")
                    .iter()
                    .position(|c| Some(c.key()) == cur)
                    .unwrap_or(0);
                self.fl.dialog = Some(Dialog::Projects {
                    filter: String::new(),
                    sel,
                    create: None,
                });
                return iced::widget::operation::focus(PROJECTS_INPUT);
            }
            FleetMsg::ProjectsOpenForNode(node) => {
                self.palette.close();
                self.modal = None;
                let parent = self.default_project_parent_for(&node);
                self.fl.dialog = Some(Dialog::Projects {
                    filter: String::new(),
                    sel: 0,
                    create: Some(NewProjectForm {
                        node,
                        create_new: false,
                        parent,
                        name: String::new(),
                        desc: String::new(),
                        init_git: true,
                        browser: None,
                        error: None,
                    }),
                });
                return iced::widget::operation::focus(PROJECT_NAME_INPUT);
            }
            FleetMsg::ProjectsFilter(f) => {
                if let Some(Dialog::Projects { filter, sel, .. }) = &mut self.fl.dialog {
                    *filter = f;
                    *sel = 0;
                }
            }
            FleetMsg::ProjectsPick(i) => {
                if let Some(Dialog::Projects { sel, .. }) = &mut self.fl.dialog {
                    *sel = i;
                }
            }
            FleetMsg::ProjectsOpenSelected => {
                let Some(Dialog::Projects { filter, sel, .. }) = &self.fl.dialog else {
                    return Task::none();
                };
                let rows = self.project_dialog_rows(filter);
                let Some(card) = rows.get(*sel) else {
                    return Task::none();
                };
                let msg = if card.general && card.node.is_local() {
                    Msg::Nav(NavMsg::General)
                } else {
                    Msg::Nav(NavMsg::OpenProject(card.key()))
                };
                self.fl.dialog = None;
                return Task::done(msg);
            }
            FleetMsg::ProjectsBrowse => {
                self.fl.dialog = None;
                return Task::done(Msg::Nav(NavMsg::PickFolder));
            }
            FleetMsg::ProjectsCreateStep(open) => {
                let default_node = match &self.screen {
                    Screen::Node(n) => n.clone(),
                    _ => self
                        .current_project()
                        .map(|p| p.node)
                        .unwrap_or_else(NodeId::local),
                };
                let parent = self.default_project_parent_for(&default_node);
                if let Some(Dialog::Projects { create, .. }) = &mut self.fl.dialog {
                    match (open, create.is_some()) {
                        (true, false) => {
                            *create = Some(NewProjectForm {
                                node: default_node,
                                create_new: false,
                                parent,
                                name: String::new(),
                                desc: String::new(),
                                init_git: true,
                                browser: None,
                                error: None,
                            });
                            return iced::widget::operation::focus(PROJECT_NAME_INPUT);
                        }
                        (false, true) => {
                            if let Some(form) = create.as_mut() {
                                if form.browser.is_some() {
                                    form.browser = None;
                                    return Task::none();
                                }
                            }
                            *create = None;
                            return iced::widget::operation::focus(PROJECTS_INPUT);
                        }
                        (false, false) => self.fl.dialog = None,
                        _ => {}
                    }
                }
            }
            FleetMsg::ProjectMode(create_new) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.create_new = create_new;
                    form.error = None;
                }
            }
            FleetMsg::ProjectNode(node) => {
                let parent = self.default_project_parent_for(&node);
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    if form.node != node {
                        form.node = node;
                        form.parent = parent;
                        form.browser = None;
                        form.error = None;
                    }
                }
            }
            FleetMsg::ProjectParent(s) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.parent = s;
                    form.error = None;
                }
            }
            FleetMsg::ProjectBrowseParent => {
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &self.fl.dialog
                else {
                    return Task::none();
                };
                if !form.node.is_local() {
                    let p = form.parent.trim().to_string();
                    return self.handle_fleet(FleetMsg::ProjectRemoteBrowse(p));
                }
                let start = if !form.parent.trim().is_empty() {
                    Some(expand_tilde(form.parent.trim()))
                } else {
                    Some(self.default_project_parent())
                };
                return Task::perform(pick_folder("Choose parent folder", start), |r| {
                    Msg::Fleet(FleetMsg::ProjectParentPicked(r))
                });
            }
            FleetMsg::ProjectParentPicked(Ok(path)) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.parent = path;
                    form.error = None;
                }
            }
            FleetMsg::ProjectParentPicked(Err(e)) => {
                if e != "cancelled" {
                    self.push_event(&e, None);
                }
            }
            FleetMsg::ProjectRemoteBrowse(path) => {
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                else {
                    return Task::none();
                };
                let node = form.node.clone();
                form.browser = Some(RemoteBrowser {
                    loading: true,
                    path: path.clone(),
                    parent: form.browser.as_ref().and_then(|b| b.parent.clone()),
                    dirs: form
                        .browser
                        .as_ref()
                        .map(|b| b.dirs.clone())
                        .unwrap_or_default(),
                    error: None,
                });
                let d = Daemon::for_node(&node);
                let node_for_msg = node.clone();
                return Task::perform(
                    tokio::task::spawn_blocking(move || {
                        d.with_conn(|c| c.list_dirs(&path)).map_err(|e| {
                            if protoagent_protocol::is_unknown_request(&e) {
                                "this daemon cannot browse folders yet: update and restart it"
                                    .to_string()
                            } else {
                                format!("{e:#}")
                            }
                        })
                    }),
                    move |r| {
                        let res = match r {
                            Ok(inner) => inner,
                            Err(e) => Err(e.to_string()),
                        };
                        Msg::Fleet(FleetMsg::ProjectRemoteListed(node_for_msg, res))
                    },
                );
            }
            FleetMsg::ProjectRemoteListed(node, res) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    if form.node != node {
                        return Task::none();
                    }
                    match res {
                        Ok(listing) => {
                            form.browser = Some(RemoteBrowser {
                                loading: false,
                                path: listing.path,
                                parent: listing.parent,
                                dirs: listing.dirs,
                                error: None,
                            });
                        }
                        Err(e) => {
                            form.browser = Some(RemoteBrowser {
                                loading: false,
                                path: form
                                    .browser
                                    .as_ref()
                                    .map(|b| b.path.clone())
                                    .unwrap_or_else(|| form.parent.clone()),
                                parent: None,
                                dirs: Vec::new(),
                                error: Some(e),
                            });
                        }
                    }
                }
            }
            FleetMsg::ProjectRemoteClose => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.browser = None;
                }
            }
            FleetMsg::ProjectRemotePickParent(path) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.parent = path;
                    form.browser = None;
                    form.error = None;
                }
            }
            FleetMsg::ProjectRemoteOpenFolder(path) => {
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &self.fl.dialog
                else {
                    return Task::none();
                };
                let project = ProjectKey {
                    node: form.node.clone(),
                    path,
                };
                self.fl.dialog = None;
                return Task::done(Msg::Nav(NavMsg::OpenProject(project)));
            }
            FleetMsg::ProjectName(s) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.name = s;
                    form.error = None;
                }
            }
            FleetMsg::ProjectDesc(s) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.desc = s;
                    form.error = None;
                }
            }
            FleetMsg::ProjectInitGit(v) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.init_git = v;
                }
            }
            FleetMsg::ProjectCreateSubmit => {
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                else {
                    return Task::none();
                };
                let node = form.node.clone();
                let raw_parent = form.parent.trim().to_string();
                if !form.create_new {
                    if raw_parent.is_empty() {
                        form.error = Some("Enter or browse a project folder".to_string());
                        return Task::none();
                    }
                    let path = if node.is_local() {
                        expand_tilde(&raw_parent)
                    } else {
                        raw_parent
                    };
                    self.fl.dialog = None;
                    return Task::done(Msg::Nav(NavMsg::OpenProject(ProjectKey { node, path })));
                }
                let name = form.name.trim().to_string();
                let desc = form.desc.trim().to_string();
                let init_git = form.init_git;
                if let Some(err) = validate_new_project(&raw_parent, &name) {
                    form.error = Some(err.to_string());
                    return Task::none();
                }
                if node.is_local() {
                    let parent = expand_tilde(&raw_parent);
                    let full = std::path::PathBuf::from(&parent).join(&name);
                    return Task::perform(
                        tokio::task::spawn_blocking(move || {
                            create_project_on_disk(&full, &name, &desc, init_git)
                        }),
                        |r| match r {
                            Ok(res) => Msg::Fleet(FleetMsg::ProjectCreateResult(res)),
                            Err(e) => Msg::Fleet(FleetMsg::ProjectCreateResult(Err(e.to_string()))),
                        },
                    );
                }
                let d = Daemon::for_node(&node);
                return Task::perform(
                    tokio::task::spawn_blocking(move || {
                        d.with_conn(|c| c.project_create(&raw_parent, &name, &desc, init_git))
                            .map(|path| ProjectKey { node, path })
                            .map_err(|e| {
                                if protoagent_protocol::is_unknown_request(&e) {
                                    "this daemon cannot create projects yet: update and restart it"
                                        .to_string()
                                } else {
                                    format!("{e:#}")
                                }
                            })
                    }),
                    |r| match r {
                        Ok(res) => Msg::Fleet(FleetMsg::ProjectCreateResult(res)),
                        Err(e) => Msg::Fleet(FleetMsg::ProjectCreateResult(Err(e.to_string()))),
                    },
                );
            }
            FleetMsg::ProjectCreateResult(Ok(project)) => {
                self.fl.dialog = None;
                return Task::done(Msg::Nav(NavMsg::OpenProject(project)));
            }
            FleetMsg::ProjectCreateResult(Err(e)) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.error = Some(e);
                } else {
                    self.push_event(&e, None);
                }
            }
            FleetMsg::Move(d) => match &self.fl.dialog {
                Some(Dialog::Add(a)) => {
                    let n = a.suggestions.len() as i32;
                    let mut i = a.sel.map_or(-1, |i| i as i32);
                    // skip hosts that are nodes already
                    for _ in 0..n {
                        i = (i + d).rem_euclid(n);
                        if !self.is_node(&a.suggestions[i as usize].0) {
                            return self.handle_fleet(FleetMsg::AddPick(i as usize));
                        }
                    }
                }
                Some(Dialog::NewSession {
                    setup: Some(at), ..
                }) => {
                    let n = self.setup_rows().len() as i32;
                    let to = ((*at as i32).min(n - 1) + d).clamp(0, n - 1) as usize;
                    if let Some(Dialog::NewSession { setup, .. }) = &mut self.fl.dialog {
                        *setup = Some(to);
                    }
                }
                Some(Dialog::NewSession { filter, sel, .. }) => {
                    // unreachable nodes stay visible but are skipped
                    let live: Vec<usize> = (self.new_session_rows(filter).iter().enumerate())
                        .filter(|(_, w)| w.live)
                        .map(|(i, _)| i)
                        .collect();
                    let at = live.iter().position(|i| i == sel).map_or(-1, |p| p as i32);
                    let to = (at + d).clamp(0, live.len() as i32 - 1);
                    if let Some(&i) = usize::try_from(to).ok().and_then(|t| live.get(t)) {
                        return self.handle_fleet(FleetMsg::NewPick(i));
                    }
                }
                Some(Dialog::Projects {
                    filter,
                    sel,
                    create: None,
                }) => {
                    let n = self.project_dialog_rows(filter).len() as i32;
                    if n > 0 {
                        let to = (*sel as i32 + d).clamp(0, n - 1) as usize;
                        return self.handle_fleet(FleetMsg::ProjectsPick(to));
                    }
                }
                _ => {}
            },
            FleetMsg::Enter => match &self.fl.dialog {
                Some(Dialog::Add(a)) if matches!(a.result, Some(Ok(_))) => {
                    return self.handle_fleet(FleetMsg::AddSave)
                }
                Some(Dialog::Add(_)) => return self.handle_fleet(FleetMsg::AddTest),
                Some(Dialog::Look { .. }) => return self.handle_fleet(FleetMsg::LookSave),
                Some(Dialog::Remove(id)) => {
                    let id = id.clone();
                    return self.handle_fleet(FleetMsg::RemoveConfirm(id));
                }
                Some(Dialog::NewSession { .. }) => return self.handle_fleet(FleetMsg::NewStart),
                Some(Dialog::Projects {
                    create: Some(_), ..
                }) => return self.handle_fleet(FleetMsg::ProjectCreateSubmit),
                Some(Dialog::Projects { create: None, .. }) => {
                    return self.handle_fleet(FleetMsg::ProjectsOpenSelected)
                }
                None => {}
            },
            FleetMsg::DialogClose => self.fl.dialog = None,
            FleetMsg::Restored(session, skipped) => {
                if !session.node.is_local() {
                    let mut text = format!("Back on {} · screen restored", session.node);
                    if skipped > 0 {
                        let mb = skipped as f64 / 1024.0 / 1024.0;
                        text += &format!(", {mb:.1} MB of output skipped");
                    }
                    self.fl.toast = Some((text, TOAST_TICKS));
                }
            }
            FleetMsg::ToastClose => self.fl.toast = None,
        }
        Task::none()
    }

    /// Why the add dialog's name cannot be saved, if it cannot.
    pub fn add_id_problem(&self, a: &AddNode) -> Option<&'static str> {
        let id = a.id();
        if !nodes::valid_id(&id) {
            Some("Name: letters, digits, - _ . (up to 64)")
        } else if self.fl.fleet.get(&NodeId::new(&id)).is_some() {
            Some("A node with this name exists")
        } else {
            None
        }
    }

    /// `host` is a node already (the add dialog greys it out).
    pub fn is_node(&self, host: &str) -> bool {
        self.fl.fleet.nodes.iter().any(|v| v.node.host == host)
    }

    /// The live "project on node" row the new-session dialog points at.
    pub fn new_session_pick(&self) -> Option<Where> {
        let Some(Dialog::NewSession { filter, sel, .. }) = &self.fl.dialog else {
            return None;
        };
        self.new_session_rows(filter)
            .into_iter()
            .nth(*sel)
            .filter(|w| w.live)
    }

    /// The pickable agents of every project, and the current one, in `AGENT_ORDER`.
    pub fn new_session_agents(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .states
            .values()
            .flat_map(|p| {
                p.profiles
                    .iter()
                    .filter(|x| x.pickable)
                    .map(|x| x.name.clone())
            })
            .chain([self.new_agent.clone()])
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let rank = |n: &String| {
            AGENT_ORDER
                .iter()
                .position(|x| x == n)
                .unwrap_or(usize::MAX)
        };
        names.sort_by_key(|n| (rank(n), n.clone()));
        names
    }

    /// Rows of the setup step: the agent, the launch settings it takes, and the view.
    pub fn setup_rows(&self) -> Vec<SetupRow> {
        let agents = self.new_session_agents();
        let mut rows = vec![SetupRow {
            title: "Agent",
            cur: agents
                .iter()
                .position(|a| *a == self.new_agent)
                .unwrap_or(0),
            opts: agents
                .into_iter()
                .map(|a| (a.clone(), Msg::View(ViewMsg::SetAgent(a))))
                .collect(),
        }];
        let set = |o| Msg::View(ViewMsg::SetLaunch(o));
        for f in crate::modal::launch_fields(
            &self.new_agent,
            &self.launch,
            &self.agy_models,
            &self.agy_custom_agents,
        ) {
            rows.push(SetupRow {
                title: f.title,
                cur: f.cur,
                opts: f.opts.into_iter().map(|(l, o)| (l, set(o))).collect(),
            });
        }
        if persist::agent_caps(&self.new_agent).headless {
            let view = |headless| {
                set(persist::LaunchOpts {
                    headless,
                    ..self.launch.clone()
                })
            };
            rows.push(SetupRow {
                title: "View",
                cur: usize::from(self.launch.headless),
                opts: vec![
                    ("Terminal".into(), view(false)),
                    ("Feed".into(), view(true)),
                ],
            });
        }
        rows
    }

    /// "project on node" rows of the new-session dialog: this machine first, then the nodes;
    /// `filter` matches the project name, its path or the node.
    /// Splits a leading agent name off the new-session query: `agy foo` → (`agy`, `foo`).
    pub fn split_new_query<'a>(&self, filter: &'a str) -> (Option<String>, &'a str) {
        let (word, rest) = filter.split_once(' ').unwrap_or((filter, ""));
        let agent = self
            .new_session_agents()
            .into_iter()
            .find(|a| a.eq_ignore_ascii_case(word));
        match agent {
            Some(a) => (Some(a), rest.trim_start()),
            None => (None, filter),
        }
    }

    pub fn new_session_rows(&self, filter: &str) -> Vec<Where> {
        let q = self.split_new_query(filter).1.to_lowercase();
        let nodes: std::collections::HashMap<NodeId, (String, bool)> = self
            .node_ids()
            .into_iter()
            .map(|n| (n.clone(), (self.node_host(&n), self.node_live(&n))))
            .collect();
        // one pass over rail_cards() (already in node order), not one per node
        let mut out = Vec::new();
        for c in self.rail_cards() {
            let Some((host, live)) = nodes.get(&c.node) else {
                continue;
            };
            let hit = [&c.name, &c.path, host]
                .iter()
                .any(|s| s.to_lowercase().contains(&q));
            if hit {
                out.push(Where {
                    project: c.key(),
                    name: c.name.clone(),
                    host: host.clone(),
                    live: *live,
                });
            }
        }
        out
    }

    /// Projects shown in step 1 of `Dialog::Projects`, filtered by name, path, or node.
    pub fn project_dialog_rows(&self, filter: &str) -> Vec<&data::HomeCard> {
        let q = filter.trim().to_lowercase();
        let mut out: Vec<&data::HomeCard> = self
            .rail_cards()
            .into_iter()
            .filter(|c| {
                q.is_empty()
                    || c.name.to_lowercase().contains(&q)
                    || c.path.to_lowercase().contains(&q)
                    || self.node_host(&c.node).to_lowercase().contains(&q)
            })
            .collect();
        out.sort_by_key(|c| (!c.node.is_local(), !c.general));
        out
    }

    /// Suggested parent directory for creating or browsing a new project on `node`.
    pub fn default_project_parent_for(&self, node: &NodeId) -> String {
        if node.is_local() {
            return self.default_project_parent();
        }
        let parent_of = |p: &str| {
            std::path::Path::new(p)
                .parent()
                .map(|x| x.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(cur) = self.current_project() {
            if cur.node == *node {
                if let Some(p) = parent_of(&cur.path) {
                    return p;
                }
            }
        }
        if let Some(nv) = self.nodes.get(node) {
            if let Some(c) = nv.home.cards.iter().find(|c| !c.general) {
                if let Some(p) = parent_of(&c.path) {
                    return p;
                }
            }
            if let Some(c) = nv.home.cards.iter().find(|c| c.general) {
                return c.path.clone();
            }
        }
        "~".into()
    }

    /// Suggested parent directory for creating or browsing a new local project.
    pub fn default_project_parent(&self) -> String {
        let parent_of = |p: &str| {
            std::path::Path::new(p)
                .parent()
                .map(|x| x.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(cur) = self.current_project() {
            if cur.node.is_local() && cur.path != data::general_path() {
                if let Some(p) = parent_of(&cur.path) {
                    return p;
                }
            }
        }
        if let Some(c) = self
            .local()
            .home
            .cards
            .iter()
            .find(|c| !c.general && c.path != data::general_path())
        {
            if let Some(p) = parent_of(&c.path) {
                return p;
            }
        }
        let projects = crate::home().join("projects");
        if projects.is_dir() {
            return projects.to_string_lossy().to_string();
        }
        crate::home().to_string_lossy().to_string()
    }
}

/// Expands a leading `~` or `~/` to the user's home directory.
pub(crate) fn expand_tilde(path: &str) -> String {
    if path == "~" {
        crate::home().to_string_lossy().to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        crate::home().join(rest).to_string_lossy().to_string()
    } else {
        path.to_string()
    }
}

/// Checks the parent path and folder name before creating a new project on disk.
pub(crate) fn validate_new_project(parent: &str, name: &str) -> Option<&'static str> {
    if parent.is_empty() {
        return Some("Choose a parent folder");
    }
    if name.is_empty() {
        return Some("Enter a project name");
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Some("Folder name cannot contain slashes or dots");
    }
    None
}

fn create_project_on_disk(
    full: &std::path::Path,
    name: &str,
    desc: &str,
    init_git: bool,
) -> Result<ProjectKey, String> {
    std::fs::create_dir_all(full).map_err(|e| format!("create folder: {e}"))?;
    if init_git && !full.join(".git").exists() {
        let out = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(full)
            .output()
            .map_err(|e| format!("git init: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("git init failed: {err}"));
        }
    }
    let path_str = full.to_string_lossy().to_string();
    protoagent_core::store::project_init(&path_str, name, desc)
        .map_err(|e| format!("initialize project: {e:#}"))?;
    Ok(ProjectKey::local(path_str))
}

/// `nodes::check` off the UI thread; every finished step is a message, then the result.
fn run_check(gen: u64, id: String, host: String) -> Task<Msg> {
    Task::run(
        iced::stream::channel(
            8,
            move |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                use iced::futures::SinkExt;
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
                std::thread::spawn(move || {
                    let tx2 = tx.clone();
                    let r = nodes::check(crate::home(), &id, &host, &mut |step, r| {
                        let r = r.map_err(|st| st.word().to_string());
                        let _ = tx2.send(Msg::Fleet(FleetMsg::AddStep(gen, step, r)));
                    });
                    let _ = tx.send(Msg::Fleet(FleetMsg::AddDone(gen, Box::new(r))));
                });
                while let Some(m) = rx.recv().await {
                    if out.send(m).await.is_err() {
                        return;
                    }
                }
            },
        ),
        |m| m,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(node: &NodeId, path: &str, name: &str) -> data::HomeCard {
        data::HomeCard {
            node: node.clone(),
            path: path.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn add_host_drops_a_pasted_ssh_prefix() {
        let mut app = App::default();
        app.fl.dialog = Some(Dialog::Add(AddNode::default()));
        let _ = app.handle_fleet(FleetMsg::AddHost(" ssh  mike@10.0.0.1 ".into()));
        let Some(Dialog::Add(a)) = &app.fl.dialog else {
            panic!("dialog closed");
        };
        assert_eq!(a.host, "mike@10.0.0.1");
    }

    /// A node with no tunnel in this window reads as unreachable: its rows stay, inactive,
    /// and ↑↓ skips them.
    #[test]
    fn new_session_rows_keep_down_nodes_but_skip_them() {
        let mut app = App::default();
        let gpu = NodeId::new("gpu");
        app.fl.fleet.nodes.push(Remote {
            node: Node {
                id: "gpu".into(),
                host: "mike@gpu".into(),
                socket: "/s".into(),
                ..Default::default()
            },
            state: NodeState::offline("gone"),
            latency_ms: 0,
            machine: None,
            seen: 0,
            busy: false,
        });
        app.local_node().ok = true;
        app.local_node().home.cards = vec![card(&NodeId::local(), "/a", "alpha")];
        app.nodes.entry(gpu.clone()).or_default().home.cards = vec![card(&gpu, "/r", "ranker")];
        let rows = app.new_session_rows("");
        let got: Vec<_> = rows.iter().map(|w| (w.name.as_str(), w.live)).collect();
        assert_eq!(got, [("alpha", true), ("ranker", false)]);
        assert_eq!(app.new_session_rows("gpu").len(), 1, "matches the node");
        app.fl.dialog = Some(Dialog::NewSession {
            filter: String::new(),
            sel: 0,
            setup: None,
        });
        let _ = app.handle_fleet(FleetMsg::Move(1));
        assert!(matches!(
            app.fl.dialog,
            Some(Dialog::NewSession { sel: 0, .. })
        ));
        // Enter on a dead row starts nothing and keeps the dialog
        app.fl.dialog = Some(Dialog::NewSession {
            filter: String::new(),
            sel: 1,
            setup: None,
        });
        let _ = app.handle_fleet(FleetMsg::NewStart);
        assert!(app.fl.dialog.is_some());
    }

    /// Tab opens the setup step, ↓ and → change the focused setting, Esc goes back, then closes.
    #[test]
    fn new_session_setup_keys() {
        let mut app = App::default();
        app.local_node().ok = true;
        app.local_node().home.cards = vec![card(&NodeId::local(), "/a", "alpha")];
        app.new_agent = "claude".into();
        app.launch.effort = String::new();
        app.fl.dialog = Some(Dialog::NewSession {
            filter: String::new(),
            sel: 0,
            setup: None,
        });
        let _ = app.handle_fleet(FleetMsg::NewSetup(true));
        let titles: Vec<_> = app.setup_rows().iter().map(|r| r.title).collect();
        assert_eq!(titles, ["Agent", "Model", "Effort", "Permissions", "View"]);
        let _ = app.handle_fleet(FleetMsg::Move(2));
        assert!(matches!(
            app.fl.dialog,
            Some(Dialog::NewSession { setup: Some(2), .. })
        ));
        let task = app.handle_fleet(FleetMsg::NewCycle(1));
        assert_eq!(task.units(), 1, "sends the next effort");
        let rows = app.setup_rows();
        let Msg::View(ViewMsg::SetLaunch(o)) = &rows[2].opts[1].1 else {
            panic!("effort options set the launch settings");
        };
        assert_eq!(o.effort, "low");
        // a narrower agent picked with the mouse: the arrows act on its last row, the agent
        let profile = |name: &str| data::ProfileInfo {
            name: name.into(),
            mem_max: None,
            detects: true,
            forks: false,
            pickable: true,
        };
        app.states
            .entry(ProjectKey::local("/a"))
            .or_default()
            .profiles = vec![profile("claude"), profile("opencode")];
        app.new_agent = "opencode".into();
        assert_eq!(app.setup_rows().len(), 1);
        assert_eq!(app.handle_fleet(FleetMsg::NewCycle(-1)).units(), 1);
        app.new_agent = "claude".into();
        // a leading agent name picks the agent; the rest searches projects
        let _ = app.handle_fleet(FleetMsg::NewFilter("opencode al".into()));
        assert_eq!(app.new_agent, "opencode");
        assert_eq!(app.new_session_rows("opencode al").len(), 1);
        assert_eq!(app.new_session_rows("opencode zz").len(), 0);
        let _ = app.handle_fleet(FleetMsg::NewFilter("alp".into()));
        assert_eq!(app.new_agent, "opencode", "a project query keeps the agent");
        app.new_agent = "claude".into();
        let _ = app.handle_fleet(FleetMsg::NewSetup(false));
        assert!(matches!(
            app.fl.dialog,
            Some(Dialog::NewSession { setup: None, .. })
        ));
        let _ = app.handle_fleet(FleetMsg::NewSetup(false));
        assert!(app.fl.dialog.is_none());
    }

    #[test]
    fn restored_toast_only_for_a_node() {
        let mut app = App::default();
        let _ = app.handle_fleet(FleetMsg::Restored(SessionKey::local("a"), 0));
        assert!(app.fl.toast.is_none());
        let s = SessionKey {
            node: NodeId::new("gpu"),
            id: "a".into(),
        };
        let _ = app.handle_fleet(FleetMsg::Restored(s, 3 * 1024 * 1024 / 2));
        assert_eq!(
            app.fl.toast.as_ref().map(|t| t.0.as_str()),
            Some("Back on gpu · screen restored, 1.5 MB of output skipped")
        );
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn counts_agents_most_first_ties_by_name() {
        let got = count_agents(["shell", "claude", "agy", "claude", "agy", "claude"].into_iter());
        let want = [("claude", 3), ("agy", 2), ("shell", 1)].map(|(a, n)| (a.to_string(), n));
        assert_eq!(got, want);
    }

    #[test]
    fn summary_lists_running_then_agents() {
        let load = NodeLoad {
            reachable: true,
            halted: false,
            running: 3,
            agents: vec![("claude".into(), 10), ("agy".into(), 5)],
        };
        assert_eq!(load.summary(), "3 running · 10 claude · 5 agy");
    }

    #[test]
    fn validate_and_create_project_on_disk() {
        assert!(validate_new_project("", "demo").is_some());
        assert!(validate_new_project("/tmp", "").is_some());
        assert!(validate_new_project("/tmp", "a/b").is_some());
        assert!(validate_new_project("/tmp", "..").is_some());
        assert!(validate_new_project("/tmp", "demo").is_none());

        let tmp =
            std::env::temp_dir().join(format!("protoagent-proj-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let target = tmp.join("billing-service");
        let key = create_project_on_disk(&target, "billing-service", "Billing API", true)
            .expect("project creates");
        assert_eq!(key.path, target.to_string_lossy());
        assert!(target.join(".protoagent").is_dir());
        assert!(target.join(".git").is_dir());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
