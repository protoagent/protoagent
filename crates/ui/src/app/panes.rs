//! Tabs and panes: switching, closing, resizing, dragging and splitting terminal panes.

use crate::*;

impl App {
    pub(crate) fn handle_panes(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::ShowTerminals => {
                if !self.ws.is_empty() {
                    self.screen = Screen::Terminal;
                }
                Task::none()
            }
            Msg::SelectTab(i) => {
                if let Some(t) = self.ws.tabs.get(i) {
                    let focus = t.focus;
                    self.ws.focus(i, focus);
                    self.screen = Screen::Terminal;
                }
                Task::none()
            }
            Msg::CloseTab(i) => {
                self.ws.close_tab(i);
                self.after_close()
            }
            Msg::CycleTab(d) => {
                let path = self.current_project_path();
                self.ws.cycle_tab(d, path.as_deref());
                Task::none()
            }
            Msg::PaneClicked(pane) => {
                self.ws.focus(self.ws.active, pane);
                Task::none()
            }
            Msg::PaneResized(pane_grid::ResizeEvent { split, ratio }) => {
                if let Some(t) = self.ws.tabs.get_mut(self.ws.active) {
                    t.grid.resize(split, ratio);
                }
                Task::none()
            }
            Msg::PaneDragged(ev) => {
                if let (pane_grid::DragEvent::Dropped { pane, target }, Some(t)) =
                    (ev, self.ws.tabs.get_mut(self.ws.active))
                {
                    t.grid.drop(pane, target);
                }
                Task::none()
            }
            Msg::FocusAdjacent(dir) => {
                if let Some(t) = self.ws.tab() {
                    if let Some(p) = t.grid.adjacent(t.focus, dir) {
                        self.ws.focus(self.ws.active, p);
                    }
                }
                Task::none()
            }
            Msg::SplitPane(axis) => {
                // как в Warp: сплит = новый терминал рядом (тот же агент и проект)
                let Some(t) = self.ws.focused() else {
                    return Task::done(self.new_terminal_msg());
                };
                let agent = self
                    .find(&t.id)
                    .map(|(_, a)| a.agent.clone())
                    .unwrap_or_else(|| self.new_agent.clone());
                let path = t.path.clone();
                self.pending_split = Some(axis);
                Task::done(Msg::NewAdhoc { path, agent })
            }
            Msg::ClosePane(id) => {
                let id = id.or_else(|| self.ws.focused_id().map(String::from));
                if let Some(id) = id {
                    let name = self.name_of(&id);
                    self.ws.close_id(&id);
                    self.push_event(
                        &format!("{name}: detached — keeps running in the daemon"),
                        Some(id),
                    );
                }
                self.after_close()
            }

            _ => Task::none(),
        }
    }

    /// После закрытия панели/вкладки: терминалов не осталось — к проекту.
    pub(crate) fn after_close(&mut self) -> Task<Msg> {
        if self.ws.is_empty() && self.screen == Screen::Terminal {
            self.screen = match self.selected.as_ref() {
                Some((p, _)) => Screen::Project(p.clone()),
                None => Screen::Home,
            };
        }
        Task::none()
    }
}
