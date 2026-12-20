//! Modal dialogs and the settings screen: pin, delete, budget, scale and Ctrl+scroll.

use crate::*;

/// Modal and settings messages, `Msg::Modal`.
#[derive(Debug, Clone)]
pub enum ModalMsg {
    Pin {
        project: ProjectKey,
        session: SessionKey,
    },
    /// Delete… on a session; deletes directly without a modal when `prefs.confirm_delete` is off
    Delete {
        project: ProjectKey,
        session: SessionKey,
        name: String,
    },
    /// Delete… on an agent conversation in History
    DeleteConversation {
        project: ProjectKey,
        agent: String,
        conversation: String,
        title: String,
    },
    Rename {
        project: ProjectKey,
        session: SessionKey,
    },
    Budget {
        project: ProjectKey,
        session: SessionKey,
    },
    /// Move to… on a session
    Move {
        project: ProjectKey,
        session: SessionKey,
    },
    /// the Move dialog's target node
    MoveTo(NodeId),
    Name(String),
    Desc(String),
    Close,
    OpenSettings,
    SettingsGo(SettingsPage),
    /// back to the screen Settings was opened from
    CloseSettings,
    ToggleKeys,
}

impl App {
    /// Opens or focuses the `:settings` workspace tab without hijacking the main window if it
    /// lives in an auxiliary OS window, and updates `settings_return` for non-terminal origins.
    fn open_settings_tab(&mut self) {
        if !self.settings_focused() {
            self.settings_return = (self.screen != Screen::Terminal).then(|| self.screen.clone());
        }
        let settings = SessionKey::settings();
        if let Some((at, idx)) = self.ws.locate(&settings) {
            if matches!(at.win, crate::workspace::Win::Os(_)) {
                self.ws.activate(at, idx);
                return;
            }
        }
        self.ws.open(&ProjectKey::local(""), &settings, None);
        self.screen = Screen::Terminal;
    }

    /// Closes the `:settings` workspace tab, clears any pending shortcut capture, and restores
    /// the originating non-terminal screen when appropriate.
    pub(crate) fn close_settings_tab(&mut self) -> Task<Msg> {
        self.keys.rebinding = None;
        self.keys.note = None;
        let settings = SessionKey::settings();
        let was_focused = self.ws.focused_key() == Some(&settings);
        self.ws.close_session(&settings);
        if let Some(back) = self.settings_return.take() {
            if self.ws.is_empty() || was_focused {
                self.screen = back;
                return Task::none();
            }
        }
        self.after_close()
    }

    /// The nodes a session of `from` can move to, with their host names: every node but `from`.
    pub(crate) fn move_targets(&self, from: &NodeId) -> Vec<(NodeId, String)> {
        (self.node_ids().into_iter())
            .filter(|n| n != from)
            .map(|n| (self.node_host(&n), n))
            .map(|(h, n)| (n, h))
            .collect()
    }

    /// The projects of `node` a session can move into: (name, path), General left out.
    pub(crate) fn move_projects(&self, node: &NodeId) -> Vec<(String, String)> {
        (self.rail_cards().into_iter())
            .filter(|c| c.node == *node && !c.general)
            .map(|c| (c.name.clone(), c.path.clone()))
            .collect()
    }

    /// The project of `to` that `project` most likely is there: the one with the same folder
    /// name among `projects`; empty if none. The local target is refined by its `origin` when the plan comes.
    fn move_guess(project: &ProjectKey, projects: &[(String, String)]) -> String {
        let base = |p: &str| {
            std::path::Path::new(p)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
        };
        let want = base(&project.path);
        (projects.iter())
            .map(|(_, path)| path)
            .find(|path| want.is_some() && base(path) == want)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn handle_modal(&mut self, msg: ModalMsg) -> Task<Msg> {
        match msg {
            ModalMsg::Pin { project, session } => {
                let (name, agent) = self
                    .find(&session)
                    .map(|(_, a)| (a.name.clone(), a.agent.clone()))
                    .unwrap_or_else(|| (session.id.clone(), String::new()));
                // the auto name is "<agent>-xxxx"; older sessions have "quick-xxxx"
                let auto = name
                    .strip_prefix(&format!("{agent}-"))
                    .or_else(|| name.strip_prefix("quick-"));
                self.fields = modal::Fields {
                    name: auto.unwrap_or(&name).to_string(),
                    desc: String::new(),
                    ..Default::default()
                };
                // pin_as_role saves to the project's roles.json (General's too)
                self.modal = Some(modal::Kind::Pin {
                    dest: format!("{}/.protoagent/roles.json", project.path),
                    project,
                    session,
                });
                // the suggested name is selected: typing replaces it
                modal_focus().chain(iced::widget::operation::select_all(modal::INPUT_ID))
            }
            ModalMsg::Rename { project, session } => {
                self.rail.row_menu = None;
                // the shown title, so editing starts from what the user sees
                let name = (self.states.get(&project))
                    .and_then(|p| Some((p, p.assignments.iter().find(|a| a.id == session.id)?)))
                    .map(|(p, a)| crate::views::session_label(p, a).0)
                    .unwrap_or_else(|| self.name_of(&session));
                self.fields = modal::Fields {
                    name,
                    ..Default::default()
                };
                self.modal = Some(modal::Kind::Rename { project, session });
                modal_focus().chain(iced::widget::operation::select_all(modal::INPUT_ID))
            }
            ModalMsg::Move { project, session } => {
                self.rail.row_menu = None;
                let Some(name) = self
                    .find(&session)
                    .map(|(p, a)| crate::views::session_label(p, a).0)
                else {
                    return Task::none();
                };
                let targets = self.move_targets(&session.node);
                // a remote session comes here by default, a local one goes to the first node
                let Some(to) = (targets.iter().map(|(n, _)| n))
                    .find(|n| n.is_local())
                    .or(targets.first().map(|(n, _)| n))
                    .cloned()
                else {
                    return Task::none();
                };
                let projects = self.move_projects(&to);
                self.fields = modal::Fields {
                    name: Self::move_guess(&project, &projects),
                    ..Default::default()
                };
                self.modal = Some(modal::Kind::Move {
                    name,
                    project: project.clone(),
                    session: session.clone(),
                    projects,
                    to,
                    targets,
                    plan: None,
                    step: None,
                    error: None,
                });
                // what it carries from the source; the local clone of its origin from here
                let src = Daemon::for_node(&session.node);
                let (path, id, from) = (project.path, session.id.clone(), session.node.to_string());
                let plan = perform(
                    move || -> anyhow::Result<_> {
                        use protoagent_core::client::moves;
                        let plan = moves::plan(&mut src.connect()?, &path, &id, &from)?;
                        let dest = moves::project_for_remote(
                            &mut Daemon::local().connect_or_start()?,
                            &plan.remote,
                        )?;
                        Ok((plan, dest))
                    },
                    move |r| {
                        Msg::Session(SessionMsg::MovePlanned(
                            session,
                            r.map_err(|e| format!("{e:#}")),
                        ))
                    },
                );
                Task::batch([modal_focus(), plan])
            }
            ModalMsg::MoveTo(node) => {
                let projects = self.move_projects(&node);
                let Some(modal::Kind::Move {
                    project,
                    to,
                    projects: list,
                    error,
                    step: None,
                    ..
                }) = &mut self.modal
                else {
                    return Task::none();
                };
                self.fields.name = Self::move_guess(project, &projects);
                *list = projects;
                *to = node;
                *error = None;
                Task::none()
            }
            ModalMsg::Delete {
                project,
                session,
                name,
            } => {
                self.rail.row_menu = None;
                if !self.prefs.confirm_delete {
                    return self.handle_sessions(SessionMsg::Delete { project, session });
                }
                self.modal = Some(modal::Kind::Delete {
                    project,
                    session,
                    name,
                });
                Task::none()
            }
            ModalMsg::DeleteConversation {
                project,
                agent,
                conversation,
                title,
            } => {
                self.modal = Some(modal::Kind::DeleteConversation {
                    project,
                    agent,
                    conversation,
                    title,
                });
                Task::none()
            }
            ModalMsg::Budget { project, session } => {
                let Some((p, a)) = self.find(&session) else {
                    return Task::none();
                };
                let peak_mb = p.peaks.get(&session.id).copied().unwrap_or(0) / 1024;
                let limit = p.mem_max(&a.agent).map(String::from);
                let (high, max) = protoagent_core::store::suggest_budget(peak_mb);
                self.modal = Some(modal::Kind::Budget {
                    project,
                    agent: a.agent.clone(),
                    session,
                    peak_mb,
                    limit,
                    high,
                    max,
                });
                Task::none()
            }
            ModalMsg::Name(v) => {
                self.fields.name = v;
                Task::none()
            }
            ModalMsg::Desc(v) => {
                self.fields.desc = v;
                Task::none()
            }
            ModalMsg::OpenSettings => {
                self.palette.close();
                self.open_settings_tab();
                Task::none()
            }
            ModalMsg::SettingsGo(page) => {
                self.keys.rebinding = None;
                self.keys.note = None;
                self.settings_page = page;
                if !self.settings_focused() {
                    self.open_settings_tab();
                }
                Task::none()
            }
            ModalMsg::CloseSettings => self.close_settings_tab(),
            ModalMsg::ToggleKeys => {
                self.modal = match self.modal {
                    Some(modal::Kind::Keys) => None,
                    _ => Some(modal::Kind::Keys),
                };
                Task::none()
            }
            ModalMsg::Close => {
                self.modal = None;
                Task::none()
            }
        }
    }
}
