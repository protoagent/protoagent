//! Modal dialogs and the settings screen: pin, delete, budget, scale and Ctrl+scroll.

use crate::*;

impl App {
    pub(crate) fn handle_modal(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::ModalPin { path, id } => {
                let name = self.name_of(&id);
                self.fields = modal::Fields {
                    name: name.trim_start_matches("quick-").to_string(),
                    desc: String::new(),
                    ..Default::default()
                };
                let dest = if path == data::general_path() {
                    "~/.protoagent/assignments/".to_string()
                } else {
                    format!("{}/.protoagent/assignments/", path)
                };
                self.modal = Some(modal::Kind::Pin {
                    path,
                    dest: format!("{dest}{id}.json"),
                    id,
                });
                modal_focus()
            }
            Msg::ModalDelete { path, id, name } => {
                self.modal = Some(modal::Kind::Delete { path, id, name });
                Task::none()
            }
            Msg::ModalBudget { path, id } => {
                let Some((p, a)) = self.find(&id) else {
                    return Task::none();
                };
                let peak_mb = p.peaks.get(&id).copied().unwrap_or(0) / 1024;
                let limit = p.mem_max(&a.agent).map(String::from);
                let (high, max) = protoagent_core::store::suggest_budget(peak_mb);
                self.modal = Some(modal::Kind::Budget {
                    path,
                    agent: a.agent.clone(),
                    id,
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
            Msg::SetScale(x) => {
                self.prefs.scale = x;
                Task::none()
            }
            Msg::SetTermFont(px) => {
                // panes refit (and resize their PTYs) on the next layout
                protoagent_ui_lib::termw::set_font_size(px);
                // the clamped value, as panes see it
                self.prefs.term_font = protoagent_ui_lib::termw::font_size();
                Task::none()
            }
            Msg::SetCtrlScroll(n) => {
                self.prefs.ctrl_scroll = n;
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
