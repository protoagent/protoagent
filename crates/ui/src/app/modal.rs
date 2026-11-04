//! Modal dialogs and the settings screen: pin, delete, budget, scale and Ctrl+scroll.

use crate::*;

impl App {
    pub(crate) fn handle_modal(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::ModalPin { project, session } => {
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
            Msg::ModalDelete {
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
            Msg::ModalBudget { project, session } => {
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
            Msg::ModalName(v) => {
                self.fields.name = v;
                Task::none()
            }
            Msg::ModalDesc(v) => {
                self.fields.desc = v;
                Task::none()
            }
            Msg::OpenSettings => {
                self.palette.close();
                if !matches!(self.screen, Screen::Settings(_)) {
                    let page = Screen::Settings(SettingsPage::default());
                    self.settings_back = std::mem::replace(&mut self.screen, page);
                }
                Task::none()
            }
            Msg::SettingsGo(page) => {
                self.screen = Screen::Settings(page);
                Task::none()
            }
            Msg::CloseSettings => {
                if matches!(self.screen, Screen::Settings(_)) {
                    self.screen = std::mem::take(&mut self.settings_back);
                }
                Task::none()
            }
            Msg::ToggleKeys => {
                self.modal = match self.modal {
                    Some(modal::Kind::Keys) => None,
                    _ => Some(modal::Kind::Keys),
                };
                Task::none()
            }
            Msg::CloseModal => {
                self.modal = None;
                Task::none()
            }

            _ => Task::none(),
        }
    }
}
