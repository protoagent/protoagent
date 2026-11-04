//! Layout and view state: panels, inspector, density, launch options, window focus and size.

use crate::*;

impl App {
    pub(crate) fn handle_view(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::WindowResized(w) => {
                self.window_w = w;
                Task::none()
            }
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
            Msg::PanelDrag(side) => {
                self.panel_drag = side;
                // a project drag released outside any header: cancel it
                self.proj_drag = None;
                self.proj_drop = None;
                if self.sess_drag.take().is_some() && self.sess_moved {
                    data::save_ui_state(&self.ui_state());
                }
                Task::none()
            }
            Msg::RailResize(p) => {
                match self.panel_drag {
                    Some(true) => self.rail_w = p.x.clamp(160.0, 520.0),
                    Some(false) => self.insp_w = (self.window_w - p.x).clamp(220.0, 640.0),
                    None => {}
                }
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
            Msg::ToggleRail => {
                self.rail_open = !self.rail_open;
                Task::none()
            }
            Msg::ToggleInspector => {
                self.inspector_open = !self.inspector_open;
                Task::none()
            }
            Msg::ToggleDensity => {
                self.prefs.density = self.prefs.density.toggle();
                Task::none()
            }
            Msg::ToggleNotify => {
                self.prefs.notify = !self.prefs.notify;
                Task::none()
            }
            Msg::ToggleOptionMeta => {
                self.prefs.option_as_meta = !self.prefs.option_as_meta;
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
            Msg::ShowLimits { path, id } => {
                self.selected = Some((path, id));
                self.inspector_open = true;
                self.inspector_tab = InspectorTab::Resources;
                Task::none()
            }

            _ => Task::none(),
        }
    }
}
