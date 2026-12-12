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
mod new_project;
mod queries;
pub(crate) use new_project::*;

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
                    if node.is_local() {
                        let path = expand_tilde(&raw_parent);
                        self.fl.dialog = None;
                        return Task::done(Msg::Nav(NavMsg::OpenProject(ProjectKey {
                            node,
                            path,
                        })));
                    }
                    // the node's daemon validates the folder: its error stays in the form
                    let (d, summarize) = (Daemon::for_node(&node), self.prefs.summaries);
                    return Task::perform(
                        tokio::task::spawn_blocking(move || {
                            crate::data::open_project(&d, &raw_parent, summarize)
                                .map(|_| ProjectKey {
                                    node,
                                    path: raw_parent,
                                })
                                .map_err(|e| format!("{e:#}"))
                        }),
                        |r| match r {
                            Ok(res) => Msg::Fleet(FleetMsg::ProjectCreateResult(res)),
                            Err(e) => Msg::Fleet(FleetMsg::ProjectCreateResult(Err(e.to_string()))),
                        },
                    );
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
mod tests;

#[cfg(test)]
mod load_tests;
