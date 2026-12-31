//! The fleet (M6 stage 5, docs/ui/FLEET-DESIGN.md): `nodes.json` and the tunnel states on
//! every tick, a poll of the node screen's facts, the node actions and the add-node /
//! remove / new-session dialogs. A node's projects, sessions and GitHub come through
//! `App::nodes` like the local node's (`app/daemon.rs`, `app/gh.rs`).

use crate::fleet::{self, Remote};
use crate::*;
use protoagent_core::client::nodes::{self, Node, NodeState, Step};
use protoagent_protocol::Machine;

mod state;
pub use state::*;
mod handlers;
mod new_project;
mod queries;
pub(crate) use new_project::*;

/// Background poll cadence for remote nodes when their node screen is not open.
const REMOTE_BG_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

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

    /// Applies tunnel and `nodes.json` sync changes to `App` state.
    pub(crate) fn apply_fleet_sync(&mut self, sync: fleet::Sync) {
        for id in sync.added {
            self.nodes.entry(id).or_default();
        }
        for id in &sync.removed {
            // its projects, panes, activity, and PR tabs leave the window; nothing on the node changes
            self.nodes.remove(id);
            self.states.retain(|k, _| k.node != *id);
            self.states_lru.retain(|k| k.node != *id);
            self.activity.retain(|k, _| k.node != *id);
            self.activity_lru.retain(|k| k.node != *id);
            self.pr_viewer.open.retain(|k, _| k.node != *id);
            self.configs.retain(|k, _| k.node != *id);
            let removed_node_tabs: Vec<SessionKey> = self
                .ws
                .areas
                .values()
                .flat_map(|g| g.grid.iter())
                .flat_map(|(_, grp)| grp.tabs.iter())
                .filter(|k| (k.is_config() || k.is_project() || k.is_run()) && k.node == *id)
                .cloned()
                .collect();
            if !removed_node_tabs.is_empty() {
                for k in &removed_node_tabs {
                    self.ws.close_session(k);
                }
                let _ = self.after_close();
            }
            if self
                .files
                .editor
                .return_to
                .as_ref()
                .is_some_and(|r| match &r.dest {
                    app::ReturnDest::Screen(Screen::Node(n)) => n == id,
                    app::ReturnDest::Screen(
                        Screen::Project(p) | Screen::Prs(p, _) | Screen::Run(p, _),
                    ) => p.node == *id,
                    app::ReturnDest::WorkspaceTab(k) => k.node == *id,
                    app::ReturnDest::Screen(_) => false,
                })
            {
                self.files.editor.return_to = None;
            }
            if self.screen == Screen::Node(id.clone()) {
                self.screen = Screen::Home;
            }
        }
        for (id, before, now) in sync.changed {
            self.node_changed(&id, &before, &now);
        }
    }

    fn spawn_nodes_probe(&mut self) -> Task<Msg> {
        if self.fl.sync_busy {
            self.fl.sync_pending = true;
            return Task::none();
        }
        self.fl.sync_busy = true;
        let home = crate::home().to_path_buf();
        let seen = self.fl.fleet.nodes_key();
        perform(
            move || fleet::probe_nodes_file(&home, seen),
            |snap| Msg::Fleet(FleetMsg::NodesSynced(snap)),
        )
    }

    /// Every tick: follow tunnel states immediately, probe `nodes.json` off the UI thread,
    /// and poll the connected nodes.
    pub(crate) fn fleet_tick(&mut self) -> Task<Msg> {
        let sync = self.fl.fleet.sync_tunnel_states();
        self.apply_fleet_sync(sync);
        if let Some((_, n)) = &mut self.fl.toast {
            match n.checked_sub(1) {
                Some(left) => *n = left,
                None => self.fl.toast = None,
            }
        }
        let mut tasks = vec![self.spawn_nodes_probe()];
        let now = std::time::Instant::now();
        for v in &mut self.fl.fleet.nodes {
            if !v.live() || v.busy {
                continue;
            }
            let id = v.id();
            let on_screen = self.screen == Screen::Node(id.clone());
            let machine_rev = self.nodes.get(&id).and_then(|n| n.revisions.machine_rev);
            let due = match machine_rev {
                Some(rev) => v.last_machine_rev != Some(rev),
                None => v
                    .last_polled
                    .is_none_or(|t| now.duration_since(t) >= REMOTE_BG_POLL_INTERVAL),
            };
            if !on_screen && !due {
                continue;
            }
            v.busy = true;
            v.last_polled = Some(now);
            v.last_machine_rev = machine_rev;
            let d = Daemon::for_node(&id);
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
            if let Some(r) = self.fl.fleet.get_mut(id) {
                r.last_machine_rev = None;
            }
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
                    "{id} is {} · {} cannot be answered until it is back",
                    now.word(),
                    protoagent_ui_lib::components::count(
                        waiting,
                        "waiting session",
                        "waiting sessions"
                    )
                ));
            }
        } else if up {
            for key in self.ws.terms.keys().filter(|k| k.node == *id) {
                crate::term_cmd(key, TermCmd::Recheck);
            }
            self.push_event(&format!("{id} connected"), None);
        }
    }

    pub(crate) fn handle_fleet(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
            msg @ (FleetMsg::Polled(..)
            | FleetMsg::Fold(..)
            | FleetMsg::Open(..)
            | FleetMsg::OpenTab(..)
            | FleetMsg::NodeTab(..)
            | FleetMsg::SelectAgentClient(..)
            | FleetMsg::SelectAgentFilter(..)
            | FleetMsg::RefreshNodeConfig(..)
            | FleetMsg::NodeConfigLoaded(..)
            | FleetMsg::Retry(..)
            | FleetMsg::Menu(..)
            | FleetMsg::Shell(..)
            | FleetMsg::ShellSession(..)
            | FleetMsg::RestartDaemon(..)) => self.handle_node_action(msg),
            msg @ (FleetMsg::Remove(..)
            | FleetMsg::RemoveConfirm(..)
            | FleetMsg::LookOpen(..)
            | FleetMsg::LookLabel(..)
            | FleetMsg::LookIcon(..)
            | FleetMsg::LookSave) => self.handle_node_edit(msg),
            msg @ (FleetMsg::AddOpen
            | FleetMsg::AddHost(..)
            | FleetMsg::AddName(..)
            | FleetMsg::AddPick(..)
            | FleetMsg::AddTest
            | FleetMsg::AddStep(..)
            | FleetMsg::AddDone(..)
            | FleetMsg::AddSave) => self.handle_add_node(msg),
            msg @ (FleetMsg::NewOpen
            | FleetMsg::NewFilter(..)
            | FleetMsg::NewPick(..)
            | FleetMsg::NewPickNode(..)
            | FleetMsg::NewCycleNode(..)
            | FleetMsg::NewPickIndex(..)
            | FleetMsg::NewCycleModel
            | FleetMsg::NewToggleWorktree
            | FleetMsg::NewAttachClipboard
            | FleetMsg::NewStart
            | FleetMsg::NewSetup(..)
            | FleetMsg::NewCycle(..)) => self.handle_new_session(msg),
            msg @ (FleetMsg::ProjectsOpen
            | FleetMsg::ProjectsOpenForNode(..)
            | FleetMsg::ProjectsFilter(..)
            | FleetMsg::ProjectsPick(..)
            | FleetMsg::ProjectsOpenSelected
            | FleetMsg::ProjectsBrowse
            | FleetMsg::ProjectsCreateStep(..)) => self.handle_projects_list(msg),
            msg @ (FleetMsg::ProjectNode(..)
            | FleetMsg::ProjectParent(..)
            | FleetMsg::ProjectPathSubmit
            | FleetMsg::ProjectNewFolderToggle(..)
            | FleetMsg::ProjectNewFolderName(..)
            | FleetMsg::ProjectNewFolderCreate
            | FleetMsg::ProjectNewFolderCreated(..)
            | FleetMsg::ProjectCreateSubmit
            | FleetMsg::ProjectCreateResult(..)) => self.handle_project_form(msg),
            msg @ (FleetMsg::ProjectRemoteBrowse(..) | FleetMsg::ProjectRemoteListed(..)) => {
                self.handle_project_remote(msg)
            }
            msg @ (FleetMsg::Move(..) | FleetMsg::Enter | FleetMsg::DialogClose) => {
                self.handle_dialog_keys(msg)
            }
            FleetMsg::NodesSynced(snap) => {
                self.fl.sync_busy = false;
                if let Some(snap) = snap {
                    let sync = self.fl.fleet.apply_nodes_snapshot(snap);
                    self.apply_fleet_sync(sync);
                }
                if std::mem::take(&mut self.fl.sync_pending) {
                    return self.spawn_nodes_probe();
                }
                Task::none()
            }
            msg @ (FleetMsg::Restored(..) | FleetMsg::ToastClose) => self.handle_fleet_toast(msg),
        }
    }
}

/// `nodes::check` off the UI thread; every finished step is a message, then the result.
fn run_check(gen: u64, id: String, host: String) -> Task<Msg> {
    Task::run(
        iced::stream::channel(
            8,
            move |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                use iced::futures::SinkExt;
                let (tx, mut rx) = tokio::sync::mpsc::channel::<Msg>(64);
                std::thread::spawn(move || {
                    let tx2 = tx.clone();
                    let r = nodes::check(crate::home(), &id, &host, &mut |step, r| {
                        let r = r.map_err(|st| st.word().to_string());
                        let _ = tx2.blocking_send(Msg::Fleet(FleetMsg::AddStep(gen, step, r)));
                    });
                    let _ = tx.blocking_send(Msg::Fleet(FleetMsg::AddDone(gen, Box::new(r))));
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
mod tests;

#[cfg(test)]
mod load_tests;
