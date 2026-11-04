//! View state: inspector tabs, launch options, window focus and modifiers.

use crate::*;

impl App {
    pub(crate) fn handle_view(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::ModifiersChanged(m) => {
                self.digit_mods_held = self.keys.digit_mods() == Some(m);
                Task::none()
            }
            Msg::WindowFocused(on) => {
                self.window_focused = on;
                Task::none()
            }

            Msg::SetAgent(a) => {
                self.new_agent = a;
                Task::none()
            }
            Msg::OpenLaunch => {
                self.modal = Some(modal::Kind::Launch {
                    agent: self.new_agent.clone(),
                });
                Task::none()
            }
            Msg::SetLaunch(o) => {
                self.launch = o;
                Task::none()
            }
            Msg::InspectorTab(t) => {
                self.inspector_tab = t;
                Task::none()
            }
            Msg::ArtFilter(k) => {
                self.art_filter = k;
                Task::none()
            }
            Msg::ShowLimits { project, session } => {
                self.selected = Some((project, session));
                self.layout.inspector_open = true;
                self.inspector_tab = InspectorTab::Resources;
                Task::none()
            }

            _ => Task::none(),
        }
    }
}
