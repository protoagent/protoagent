//! One node's actions, its remove and name-and-icon dialogs, the add-node dialog.

use super::*;

impl App {
    /// The rail and node-screen actions on one node: poll, fold, open, retry, menu, shells, restart.
    pub(in crate::app::fleet) fn handle_node_action(&mut self, msg: FleetMsg) -> Task<Msg> {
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
                self.screen = Screen::Node(id.clone());
                if self.fl.node_tab == crate::NodeTab::Agents {
                    return self.ensure_node_config(id, false);
                }
            }
            FleetMsg::OpenTab(id, tab) => {
                self.fl.menu = false;
                self.queue.overlay = Overlay::Closed;
                self.fl.node_tab = tab;
                self.screen = Screen::Node(id.clone());
                if tab == crate::NodeTab::Agents {
                    return self.ensure_node_config(id, false);
                }
            }
            FleetMsg::NodeTab(tab) => {
                self.fl.node_tab = tab;
                if tab == crate::NodeTab::Agents {
                    if let Screen::Node(id) = self.screen.clone() {
                        return self.ensure_node_config(id, false);
                    }
                }
            }
            FleetMsg::SelectAgentClient(client) => {
                self.fl.node_client = client;
                self.fl.node_filter = NodeClientFilter::All;
            }
            FleetMsg::SelectAgentFilter(filter) => {
                self.fl.node_filter = filter;
            }
            FleetMsg::RefreshNodeConfig(id) => {
                return self.ensure_node_config(id, true);
            }
            FleetMsg::NodeConfigLoaded(id, res) => {
                self.fl.node_config_busy.remove(&id);
                match res {
                    Ok(Some(cfg)) => {
                        if self.fl.node_client.is_empty()
                            || !cfg.clients.iter().any(|c| c.id == self.fl.node_client)
                        {
                            self.fl.node_client = cfg
                                .clients
                                .first()
                                .map(|c| c.id.clone())
                                .unwrap_or_default();
                        }
                        self.fl
                            .node_configs
                            .insert(id.clone(), NodeConfigStatus::Loaded(Box::new(cfg)));
                        if self
                            .new_session_pick()
                            .is_some_and(|w| w.project.node == id)
                        {
                            let (avail, _) = self.new_session_node_agents(&id);
                            if !avail.is_empty() && !avail.contains(&self.launch.agent) {
                                self.launch.set_agent(avail[0].clone());
                            }
                        }
                    }
                    Ok(None) => {
                        self.fl.node_configs.insert(id, NodeConfigStatus::OldDaemon);
                    }
                    Err(err) => {
                        if matches!(
                            self.fl.node_configs.get(&id),
                            Some(NodeConfigStatus::Loaded(_))
                        ) {
                            self.push_event(&format!("{id}: refresh agent config: {err}"), None);
                        } else {
                            self.fl
                                .node_configs
                                .insert(id, NodeConfigStatus::Error(err));
                        }
                    }
                }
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// Fetches `Request::NodeConfig` from `id`'s daemon in the background (never falls back to
    /// local files for remote nodes).
    pub(in crate::app::fleet) fn ensure_node_config(
        &mut self,
        id: NodeId,
        refresh: bool,
    ) -> Task<Msg> {
        if !refresh
            && matches!(
                self.fl.node_configs.get(&id),
                Some(NodeConfigStatus::Loaded(_) | NodeConfigStatus::OldDaemon)
            )
        {
            return Task::none();
        }
        if !self.fl.node_config_busy.insert(id.clone()) {
            return Task::none();
        }
        if !matches!(
            self.fl.node_configs.get(&id),
            Some(NodeConfigStatus::Loaded(_))
        ) {
            self.fl
                .node_configs
                .insert(id.clone(), NodeConfigStatus::Loading);
        }
        let d = Daemon::for_node(&id);
        perform(
            move || {
                d.with_conn(|c| protoagent_core::client::daemon::node_config(c, refresh))
                    .map_err(|e| format!("{e:#}"))
            },
            move |res| Msg::Fleet(FleetMsg::NodeConfigLoaded(id.clone(), res)),
        )
    }

    /// The remove dialog and the name-and-icon dialog of a remote node.
    pub(in crate::app::fleet) fn handle_node_edit(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// The add-node dialog: host, name, the check and saving the node.
    pub(in crate::app::fleet) fn handle_add_node(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }
}
