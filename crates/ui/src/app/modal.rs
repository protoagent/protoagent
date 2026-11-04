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
    Budget {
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
                let name = self.name_of(&session);
                self.fields = modal::Fields {
                    name: name.trim_start_matches("quick-").to_string(),
                    desc: String::new(),
                    ..Default::default()
                };
                let dest = if project.path == data::general_path() {
                    "~/.protoagent/assignments/".to_string()
                } else {
                    format!("{}/.protoagent/assignments/", project.path)
                };
                self.modal = Some(modal::Kind::Pin {
                    dest: format!("{dest}{}.json", session.id),
                    project,
                    session,
                });
                modal_focus()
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
                self.screen = Screen::Settings(page);
                Task::none()
            }
            ModalMsg::CloseSettings => {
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
