//! Groups and their tabs: switching, closing, resizing, dragging and splitting.

use crate::*;

/// Tab and pane messages, `Msg::Pane`.
#[derive(Debug, Clone)]
pub enum PaneMsg {
    ShowTerminals,
    /// a press on a tab: bring it forward and arm its drag
    TabPress(pane_grid::Pane, usize),
    /// the cursor entered / left a group's drop zone while a tab or rail session is dragged
    DropHover(pane_grid::Pane, pane_grid::Region),
    DropLeave(pane_grid::Pane, pane_grid::Region),
    /// released over a drop zone
    Drop(pane_grid::Pane, pane_grid::Region),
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
                self.rail.drag.tab = self.ws.focused_key().cloned();
                Task::none()
            }
            PaneMsg::DropHover(pane, region) => {
                self.rail.drag.drop = Some((pane, region));
                Task::none()
            }
            PaneMsg::DropLeave(pane, region) => {
                if (self.rail.drag.drop).is_some_and(|(p, r)| p == pane && same(r, region)) {
                    self.rail.drag.drop = None;
                }
                Task::none()
            }
            PaneMsg::Drop(pane, region) => {
                let d = &mut self.rail.drag;
                d.drop = None;
                self.layout.panel_drag = None;
                let Some(session) = d.tab.take().or_else(|| d.sess.take()) else {
                    return Task::none();
                };
                // a rail session not open yet opens the usual way (a tab of the focused
                // group), then moves to the zone
                let open = match self.ws.terms.get(&session) {
                    Some(_) => Task::none(),
                    None => match self.find(&session) {
                        Some((p, _)) => {
                            let project = p.key();
                            self.ws.focus(pane);
                            let session = session.clone();
                            self.handle(Msg::Session(SessionMsg::OpenTerminal { project, session }))
                        }
                        None => return Task::none(),
                    },
                };
                if let Some(project) = self.ws.terms.get(&session).map(|t| t.project.clone()) {
                    self.ws.place(&project, &session, pane, region);
                }
                open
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

/// `Region` has no `PartialEq` in iced 0.14.
fn same(a: pane_grid::Region, b: pane_grid::Region) -> bool {
    use pane_grid::{Edge, Region};
    match (a, b) {
        (Region::Center, Region::Center) => true,
        (Region::Edge(x), Region::Edge(y)) => matches!(
            (x, y),
            (Edge::Top, Edge::Top)
                | (Edge::Bottom, Edge::Bottom)
                | (Edge::Left, Edge::Left)
                | (Edge::Right, Edge::Right)
        ),
        _ => false,
    }
}
