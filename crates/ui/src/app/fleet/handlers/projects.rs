//! The Projects dialog: its list and the unified local/remote folder explorer.

use super::*;

impl App {
    /// The Projects dialog list step: open, filter, pick, browse and switch to the explorer step.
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
                let path_input = tilde_for(&parent, &node);
                self.fl.dialog = Some(Dialog::Projects {
                    filter: String::new(),
                    sel: 0,
                    create: Some(NewProjectForm {
                        node,
                        path_input,
                        browser: FolderBrowser {
                            loading: true,
                            path: parent.clone(),
                            ..Default::default()
                        },
                        new_folder: None,
                        gen: 0,
                        error: None,
                    }),
                });
                return Task::batch([
                    self.handle_fleet(FleetMsg::ProjectRemoteBrowse(parent)),
                    iced::widget::operation::focus(PROJECT_NAME_INPUT),
                ]);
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
                            let path_input = tilde_for(&parent, &default_node);
                            *create = Some(NewProjectForm {
                                node: default_node,
                                path_input,
                                browser: FolderBrowser {
                                    loading: true,
                                    path: parent.clone(),
                                    ..Default::default()
                                },
                                new_folder: None,
                                gen: 0,
                                error: None,
                            });
                            return Task::batch([
                                self.handle_fleet(FleetMsg::ProjectRemoteBrowse(parent)),
                                iced::widget::operation::focus(PROJECT_NAME_INPUT),
                            ]);
                        }
                        (false, true) => {
                            if let Some(form) = create.as_mut() {
                                if form.new_folder.is_some() {
                                    form.new_folder = None;
                                    form.gen = form.gen.wrapping_add(1);
                                    form.error = None;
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

    /// The Add project form: node, path input, inline `+ New folder`, submit and result.
    pub(in crate::app::fleet) fn handle_project_form(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
            FleetMsg::ProjectNode(node) => {
                let parent = self.default_project_parent_for(&node);
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                else {
                    return Task::none();
                };
                if form.node != node {
                    form.path_input = tilde_for(&parent, &node);
                    form.node = node;
                    form.new_folder = None;
                    form.gen = form.gen.wrapping_add(1);
                    form.error = None;
                    form.browser = FolderBrowser {
                        loading: true,
                        path: parent.clone(),
                        ..Default::default()
                    };
                    return self.handle_fleet(FleetMsg::ProjectRemoteBrowse(parent));
                }
            }
            FleetMsg::ProjectParent(s) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.path_input = s;
                    form.error = None;
                }
            }
            FleetMsg::ProjectPathSubmit => {
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &self.fl.dialog
                else {
                    return Task::none();
                };
                let target = form.path_input.trim().to_string();
                if !target.is_empty() {
                    return self.handle_fleet(FleetMsg::ProjectRemoteBrowse(target));
                }
            }
            FleetMsg::ProjectNewFolderToggle(open) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.new_folder = open.then(String::new);
                    if !open {
                        form.gen = form.gen.wrapping_add(1);
                    }
                    form.error = None;
                    if open {
                        return iced::widget::operation::focus(PROJECT_NEW_FOLDER_INPUT);
                    }
                }
            }
            FleetMsg::ProjectNewFolderName(s) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    form.new_folder = Some(s);
                    form.error = None;
                }
            }
            FleetMsg::ProjectNewFolderCreate => {
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                else {
                    return Task::none();
                };
                let name = form.new_folder.as_deref().unwrap_or("").trim().to_string();
                if let Some(err) = validate_folder_name(&name) {
                    form.error = Some(err.to_string());
                    return Task::none();
                }
                let node = form.node.clone();
                if !node.is_local() && (form.browser.loading || !form.browser.path.starts_with('/'))
                {
                    form.error = Some("Wait for the folder to load first".to_string());
                    return Task::none();
                }
                form.gen = form.gen.wrapping_add(1);
                let gen = form.gen;
                let parent = if !form.browser.path.is_empty() {
                    form.browser.path.clone()
                } else {
                    form.path_input.trim().to_string()
                };
                if node.is_local() {
                    let node_for_msg = node.clone();
                    return Task::perform(
                        tokio::task::spawn_blocking(move || create_local_dir(&parent, &name)),
                        move |r| match r {
                            Ok(res) => Msg::Fleet(FleetMsg::ProjectNewFolderCreated(
                                node_for_msg,
                                gen,
                                res,
                            )),
                            Err(e) => Msg::Fleet(FleetMsg::ProjectNewFolderCreated(
                                node_for_msg,
                                gen,
                                Err(e.to_string()),
                            )),
                        },
                    );
                }
                let full = format!("{}/{}", parent.trim_end_matches('/'), name);
                let d = Daemon::for_node(&node);
                let node_for_msg = node.clone();
                return Task::perform(
                    tokio::task::spawn_blocking(move || {
                        d.with_conn(|c| c.create_dir(&full))
                            .map(|()| full)
                            .map_err(|e| {
                                if protoagent_protocol::is_unknown_request(&e) {
                                    "this daemon cannot create folders yet: update and restart it"
                                        .to_string()
                                } else {
                                    format!("{e:#}")
                                }
                            })
                    }),
                    move |r| match r {
                        Ok(res) => {
                            Msg::Fleet(FleetMsg::ProjectNewFolderCreated(node_for_msg, gen, res))
                        }
                        Err(e) => Msg::Fleet(FleetMsg::ProjectNewFolderCreated(
                            node_for_msg,
                            gen,
                            Err(e.to_string()),
                        )),
                    },
                );
            }
            FleetMsg::ProjectNewFolderCreated(node, gen, res) => {
                let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                else {
                    return Task::none();
                };
                if form.node != node || form.gen != gen {
                    return Task::none();
                }
                match res {
                    Ok(created_path) => {
                        form.new_folder = None;
                        form.error = None;
                        return self.handle_fleet(FleetMsg::ProjectRemoteBrowse(created_path));
                    }
                    Err(e) => {
                        form.error = Some(e);
                    }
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
                let typed = form.path_input.trim().to_string();
                let raw_path = if !form.browser.path.is_empty()
                    && typed == tilde_for(&form.browser.path, &node)
                {
                    form.browser.path.clone()
                } else {
                    typed
                };
                if raw_path.is_empty() {
                    form.error = Some("Enter or browse a project folder".to_string());
                    return Task::none();
                }
                if node.is_local() {
                    let path = expand_tilde(&raw_path);
                    if !std::path::Path::new(&path).is_dir() {
                        form.error = Some(format!("Folder does not exist: {path}"));
                        return Task::none();
                    }
                    self.fl.dialog = None;
                    return Task::done(Msg::Nav(NavMsg::OpenProject(ProjectKey { node, path })));
                }
                let (d, summarize) = (Daemon::for_node(&node), self.prefs.summaries);
                return Task::perform(
                    tokio::task::spawn_blocking(move || {
                        crate::data::open_project(&d, &raw_path, summarize)
                            .map(|_| ProjectKey {
                                node,
                                path: raw_path,
                            })
                            .map_err(|e| format!("{e:#}"))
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

    /// Unified local and remote folder listing for the Add project explorer.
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
                form.gen = form.gen.wrapping_add(1);
                let gen = form.gen;
                form.browser.loading = true;
                form.browser.error = None;
                form.error = None;
                let node_for_msg = node.clone();
                if node.is_local() {
                    return Task::perform(
                        tokio::task::spawn_blocking(move || list_local_dirs(&path)),
                        move |r| {
                            let res = match r {
                                Ok(inner) => inner,
                                Err(e) => Err(e.to_string()),
                            };
                            Msg::Fleet(FleetMsg::ProjectRemoteListed(node_for_msg, gen, res))
                        },
                    );
                }
                let d = Daemon::for_node(&node);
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
                        Msg::Fleet(FleetMsg::ProjectRemoteListed(node_for_msg, gen, res))
                    },
                );
            }
            FleetMsg::ProjectRemoteListed(node, gen, res) => {
                if let Some(Dialog::Projects {
                    create: Some(form), ..
                }) = &mut self.fl.dialog
                {
                    if form.node != node || form.gen != gen {
                        return Task::none();
                    }
                    match res {
                        Ok(listing) => {
                            form.path_input = tilde_for(&listing.path, &node);
                            form.browser = FolderBrowser {
                                loading: false,
                                path: listing.path,
                                parent: listing.parent,
                                dirs: listing.dirs,
                                project_dirs: listing.project_dirs,
                                error: None,
                            };
                        }
                        Err(e) => {
                            form.browser.loading = false;
                            form.browser.error = Some(e);
                        }
                    }
                }
            }
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }
}
