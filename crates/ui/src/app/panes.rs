//! Groups and their tabs: switching, closing, resizing, dragging and splitting.

use crate::workspace::Zone;
use crate::*;

/// The tab strips' pointer state: a tab being dragged (armed by a press on it), the zone under
/// the cursor, a tab's open menu.
#[derive(Debug, Default)]
pub struct TabDrag {
    pub tab: Option<SessionKey>,
    pub over: Option<(pane_grid::Pane, Zone)>,
    /// the tab whose right-click menu is open
    pub menu: Option<(pane_grid::Pane, usize)>,
    /// the cursor in the window while a session is dragged: its ghost follows it
    pub at: Option<iced::Point>,
}

impl App {
    /// The session being dragged onto the groups: a tab, or a rail row.
    pub(crate) fn dragged(&self) -> Option<&SessionKey> {
        self.tab_drag.tab.as_ref().or(self.rail.drag.sess.as_ref())
    }

    /// Whether any pointer drag is on: a session (tab or rail row), a project, a panel edge.
    pub(crate) fn dragging(&self) -> bool {
        self.dragged().is_some()
            || self.rail.drag.proj.is_some()
            || self.layout.panel_drag.is_some()
    }
}

/// Tab and pane messages, `Msg::Pane`.
#[derive(Debug, Clone)]
pub enum PaneMsg {
    ShowTerminals,
    /// a press on a tab: bring it forward and arm its drag
    TabPress(pane_grid::Pane, usize),
    /// the cursor entered / left a group's drop zone while a session is dragged
    DropHover(pane_grid::Pane, Zone),
    DropLeave(pane_grid::Pane, Zone),
    /// released over a drop zone
    Drop(pane_grid::Pane, Zone),
    /// a double click on a tab: it stops being the preview
    PinTab(pane_grid::Pane, usize),
    /// a tab's right-click menu: open on it, or closed
    TabMenu(Option<(pane_grid::Pane, usize)>),
    /// close a group's tabs but this one / all of them
    CloseOthers(pane_grid::Pane, usize),
    CloseGroup(pane_grid::Pane),
    /// the wheel over an overflowing strip laid out as the window: pixels of travel, positive
    /// to the right
    TabScroll(pane_grid::Pane, crate::strip::Window, f32),
    /// a layout command (`arrange`); with a tab, it is brought forward first (its menu)
    Layout(Option<(pane_grid::Pane, usize)>, crate::arrange::Cmd),
    /// the cursor moved while a session is dragged
    Pointer(iced::Point),
    CycleTab(i32),
    Clicked(pane_grid::Pane),
    Resized(pane_grid::ResizeEvent),
    Dragged(pane_grid::DragEvent),
    FocusAdjacent(pane_grid::Direction),
    Split(pane_grid::Axis),
    Close(Option<SessionKey>),
}

impl App {
    pub(crate) fn handle_panes(&mut self, msg: PaneMsg) -> Task<Msg> {
        match msg {
            PaneMsg::ShowTerminals => {
                if !self.ws.is_empty() {
                    self.screen = Screen::Terminal;
                }
                Task::none()
            }
            PaneMsg::TabPress(pane, i) => {
                self.ws.activate(pane, i);
                self.tab_drag.tab = self.ws.focused_key().cloned();
                Task::none()
            }
            PaneMsg::DropHover(pane, zone) => {
                self.tab_drag.over = Some((pane, zone));
                Task::none()
            }
            PaneMsg::DropLeave(pane, zone) => {
                // the next zone's enter may come first
                if self.tab_drag.over == Some((pane, zone)) {
                    self.tab_drag.over = None;
                }
                Task::none()
            }
            PaneMsg::Drop(pane, zone) => {
                let dragged = self.tab_drag.tab.take().or(self.rail.drag.sess.take());
                self.tab_drag.over = None;
                self.layout.panel_drag = None;
                let Some(session) = dragged else {
                    return Task::none();
                };
                let project = match self.ws.terms.get(&session) {
                    Some(t) => t.project.clone(),
                    None => match self.find(&session) {
                        Some((p, _)) => p.key(),
                        None => return Task::none(),
                    },
                };
                if self.ws.place(&project, &session, pane, zone) {
                    return self.attached(project, session);
                }
                Task::none()
            }
            PaneMsg::PinTab(pane, i) => {
                let key = (self.ws.groups.as_ref())
                    .and_then(|g| g.grid.get(pane))
                    .and_then(|grp| grp.tabs.get(i))
                    .cloned();
                if let Some(k) = key {
                    self.ws.pin(&k);
                }
                Task::none()
            }
            PaneMsg::TabMenu(at) => {
                self.tab_drag.menu = at;
                Task::none()
            }
            PaneMsg::CloseOthers(pane, i) => {
                self.tab_drag.menu = None;
                self.ws.close_others(pane, i);
                self.after_close()
            }
            PaneMsg::CloseGroup(pane) => {
                self.tab_drag.menu = None;
                self.ws.close_group(pane);
                self.after_close()
            }
            PaneMsg::TabScroll(pane, win, px) => {
                let alive: Vec<pane_grid::Pane> = self.ws.panes();
                self.strips.scroll(pane, &win, px, |p| alive.contains(p));
                Task::none()
            }
            PaneMsg::Layout(tab, cmd) => {
                self.tab_drag.menu = None;
                if let Some((pane, i)) = tab {
                    self.ws.activate(pane, i);
                }
                self.ws.run(cmd);
                Task::none()
            }
            PaneMsg::Pointer(p) => {
                self.tab_drag.at = self.dragged().is_some().then_some(p);
                Task::none()
            }
            PaneMsg::CycleTab(d) => {
                self.ws.cycle_tab(d);
                Task::none()
            }
            PaneMsg::Clicked(pane) => {
                self.ws.focus(pane);
                Task::none()
            }
            PaneMsg::Resized(pane_grid::ResizeEvent { split, ratio }) => {
                if let Some(g) = &mut self.ws.groups {
                    g.grid.resize(split, ratio);
                }
                Task::none()
            }
            PaneMsg::Dragged(ev) => {
                if let (pane_grid::DragEvent::Dropped { pane, target }, Some(g)) =
                    (ev, &mut self.ws.groups)
                {
                    g.grid.drop(pane, target);
                }
                Task::none()
            }
            PaneMsg::FocusAdjacent(dir) => {
                if let Some(p) =
                    (self.ws.groups.as_ref()).and_then(|g| g.grid.adjacent(g.focus, dir))
                {
                    self.ws.focus(p);
                }
                Task::none()
            }
            PaneMsg::Split(axis) => {
                // как в Warp: сплит = новый терминал рядом (тот же агент и проект)
                let Some(t) = self.ws.focused() else {
                    return Task::done(self.new_terminal_msg());
                };
                let agent = self
                    .find(&t.session)
                    .map(|(_, a)| a.agent.clone())
                    .unwrap_or_else(|| self.new_agent.clone());
                let project = t.project.clone();
                self.pending_split = Some(axis);
                Task::done(Msg::Session(SessionMsg::NewAdhoc { project, agent }))
            }
            PaneMsg::Close(session) => {
                let session = session.or_else(|| self.ws.focused_key().cloned());
                if let Some(session) = session {
                    let name = self.name_of(&session);
                    self.ws.close_session(&session);
                    self.push_event(
                        &format!("{name}: detached — keeps running in the daemon"),
                        Some(session),
                    );
                }
                self.after_close()
            }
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
