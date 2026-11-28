//! Modal dialogs and the settings screen: pin, delete, budget, scale and Ctrl+scroll.

use crate::*;

/// Modal and settings messages, `Msg::Modal`.
#[derive(Debug, Clone)]
pub enum ModalMsg {
    Pin {
        project: ProjectKey,
        session: SessionKey,
    },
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
    /// Move to this machine… on a remote session
    Move {
        project: ProjectKey,
        session: SessionKey,
    },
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
                self.fields = modal::Fields::default();
                self.modal = Some(modal::Kind::Move {
                    name,
                    project: project.clone(),
                    session: session.clone(),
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
            ModalMsg::Delete {
                project,
                session,
                name,
            } => {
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
                if !matches!(self.screen, Screen::Settings(_)) {
                    let page = Screen::Settings(SettingsPage::default());
                    self.settings_back = std::mem::replace(&mut self.screen, page);
                }
                Task::none()
            }
            ModalMsg::SettingsGo(page) => {
                self.rebinding = None;
                self.rebind_note = None;
                self.screen = Screen::Settings(page);
                Task::none()
            }
            ModalMsg::CloseSettings => {
                self.rebinding = None;
                self.rebind_note = None;
                if matches!(self.screen, Screen::Settings(_)) {
                    self.screen = std::mem::take(&mut self.settings_back);
                }
                Task::none()
            }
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
