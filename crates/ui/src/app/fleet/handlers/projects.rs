//! The Projects dialog: its list, the New project form and the remote folder browser.

use super::*;

impl App {
    /// The Projects dialog list step: open, filter, pick, browse and the switch to the create step.
    pub(in crate::app::fleet) fn handle_projects_list(&mut self, msg: FleetMsg) -> Task<Msg> {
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
    pub(in crate::app::fleet) fn handle_project_form(&mut self, msg: FleetMsg) -> Task<Msg> {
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
    pub(in crate::app::fleet) fn handle_project_remote(&mut self, msg: FleetMsg) -> Task<Msg> {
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
}
