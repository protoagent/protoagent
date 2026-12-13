//! `FleetMsg` handlers, one per dialog or flow; `App::handle_fleet` routes to them.

use super::*;

impl App {
    /// The rail and node-screen actions on one node: poll, fold, open, retry, menu, shells, restart.
    pub(super) fn handle_node_action(&mut self, msg: FleetMsg) -> Task<Msg> {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// The remove dialog and the name-and-icon dialog of a remote node.
    pub(super) fn handle_node_edit(&mut self, msg: FleetMsg) -> Task<Msg> {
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
    pub(super) fn handle_add_node(&mut self, msg: FleetMsg) -> Task<Msg> {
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

    /// The new-session dialog: filter, pick, setup step and start.
    pub(super) fn handle_new_session(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
                    self.launch.agent = a;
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
                    agent: self.launch.agent.clone(),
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// The Projects dialog list step: open, filter, pick, browse and the switch to the create step.
    pub(super) fn handle_projects_list(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// The New project form: mode, node, parent folder, fields, submit and its result.
    pub(super) fn handle_project_form(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// The remote folder browser of the New project form.
    pub(super) fn handle_project_remote(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// Keys shared by the fleet dialogs (Move, Enter) and closing a dialog.
    pub(super) fn handle_dialog_keys(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// The tunnel-restored toast.
    pub(super) fn handle_fleet_toast(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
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
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }
}
