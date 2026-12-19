//! Groups and their tabs: switching, closing, resizing, dragging and splitting.

use crate::workspace::{At, Win, Zone};
use crate::*;

/// The tab strips' pointer state: a tab being dragged (armed by a press on it), the zone under
/// the cursor, a tab's open menu.
#[derive(Debug, Default)]
pub struct TabDrag {
    pub tab: Option<SessionKey>,
    pub over: Option<(At, Zone)>,
    /// the tab whose right-click menu is open
    pub menu: Option<(At, usize)>,
    /// the cursor in the window while a session is dragged: its ghost follows it
    pub at: Option<(iced::window::Id, iced::Point)>,
}

impl App {
    /// The session being dragged onto the groups: a tab, or a rail row.
    pub(crate) fn dragged(&self) -> Option<&SessionKey> {
        self.tab_drag.tab.as_ref().or(self.rail.drag.sess.as_ref())
    }

    /// Whether any pointer drag is on: a session (tab or rail row), a project, a panel edge,
    /// or files from the file browser.
    pub(crate) fn dragging(&self) -> bool {
        self.dragged().is_some()
            || self.rail.drag.proj.is_some()
            || self.layout.panel_drag.is_some()
            || !self.files.drag.is_idle()
            || self.files.editor.dragging_divider.is_some()
    }
}

/// Tab and pane messages, `Msg::Pane`.
#[derive(Debug, Clone)]
pub enum PaneMsg {
    ShowTerminals,
    /// a press on a tab: bring it forward and arm its drag
    TabPress(At, usize),
    /// the cursor entered / left a group's drop zone while a session is dragged
    DropHover(At, Zone),
    DropLeave(At, Zone),
    /// released over a drop zone
    Drop(At, Zone),
    /// a double click on a tab: it stops being the preview
    PinTab(At, usize),
    /// a tab's right-click menu: open on it, or closed
    TabMenu(Option<(At, usize)>),
    /// close a group's tabs but this one / all of them
    CloseOthers(At, usize),
    CloseGroup(At),
    /// the wheel over an overflowing strip, laid out as shown with its active tab: pixels of
    /// travel, positive to the right
    TabScroll(At, crate::strip::Layout, usize, f32),
    /// a layout command (`arrange`); with a tab, it is brought forward first (its menu)
    Layout(Option<(At, usize)>, crate::arrange::Cmd),
    /// the cursor moved while a session is dragged
    Pointer(iced::window::Id, iced::Point),
    CycleTab(i32),
    Clicked(At),
    /// a window's grid: a split resized, a group dragged by its title bar
    Resized(Win, pane_grid::ResizeEvent),
    Dragged(Win, pane_grid::DragEvent),
    /// move a group into a new OS window (`App::os_windows`)
    ToNewWindow(At),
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
                let prev = self.ws.focused_key().cloned();
                self.ws.activate(pane, i);
                self.tab_drag.tab = self.ws.focused_key().cloned();
                self.unfocus_for_pane(prev.as_ref())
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
                let project = match self.ws.project_of(&session) {
                    Some(p) => p,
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
                let key = (self.ws.get(pane)).and_then(|grp| grp.tabs.get(i)).cloned();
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
            PaneMsg::TabScroll(pane, lay, active, px) => {
                let alive = self.ws.all_panes();
                (self.strips).scroll(pane, &lay, active, px, |p| alive.contains(p));
                Task::none()
            }
            PaneMsg::Layout(tab, cmd) => {
                let prev = self.ws.focused_key().cloned();
                self.tab_drag.menu = None;
                if let Some((pane, i)) = tab {
                    self.ws.activate(pane, i);
                }
                self.ws.run(cmd);
                self.unfocus_for_pane(prev.as_ref())
            }
            PaneMsg::Pointer(id, p) => {
                self.tab_drag.at = self.dragged().is_some().then_some((id, p));
                Task::none()
            }
            PaneMsg::CycleTab(d) => {
                let prev = self.ws.focused_key().cloned();
                self.ws.cycle_tab(d);
                self.unfocus_for_pane(prev.as_ref())
            }
            PaneMsg::Clicked(pane) => {
                let prev = self.ws.focused_key().cloned();
                self.ws.focus(pane);
                self.unfocus_for_pane(prev.as_ref())
            }
            PaneMsg::Resized(win, pane_grid::ResizeEvent { split, ratio }) => {
                if let Some(g) = self.ws.areas.get_mut(&win) {
                    g.grid.resize(split, ratio);
                }
                Task::none()
            }
            PaneMsg::Dragged(win, ev) => {
                if let (pane_grid::DragEvent::Dropped { pane, target }, Some(g)) =
                    (ev, self.ws.areas.get_mut(&win))
                {
                    g.grid.drop(pane, target);
                }
                Task::none()
            }
            PaneMsg::ToNewWindow(at) => self.move_to_new_window(at),
            PaneMsg::FocusAdjacent(dir) => {
                let prev = self.ws.focused_key().cloned();
                let win = self.ws.win;
                if let Some(p) = (self.ws.area(win)).and_then(|g| g.grid.adjacent(g.focus, dir)) {
                    self.ws.focus(At { win, pane: p });
                }
                self.unfocus_for_pane(prev.as_ref())
            }
            PaneMsg::Split(axis) => {
                // like Warp: split = new terminal beside it (same agent and project)
                let Some(t) = self.ws.focused() else {
                    return Task::done(self.new_terminal_msg());
                };
                let agent = self
                    .find(&t.session)
                    .map(|(_, a)| a.agent.clone())
                    .unwrap_or_else(|| self.launch.agent.clone());
                let project = t.project.clone();
                self.pending_split = Some(axis);
                Task::done(Msg::Session(SessionMsg::NewAdhoc { project, agent }))
            }
            PaneMsg::Close(session) => {
                let session = session.or_else(|| self.ws.focused_key().cloned());
                // non-terminal workspace tabs (file browser, PR viewer) have no agent to detach
                if let Some(tool) = session.as_ref().filter(|s| s.is_tool_tab()) {
                    if let Some(pr_key) = tool.pr_key() {
                        self.pr_viewer.open.remove(&pr_key);
                    }
                    self.ws.close_session(tool);
                    return self.after_close();
                }
                if let Some(session) = session.filter(|s| !s.is_tool_tab()) {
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

    /// After closing a pane/tab: prune orphaned PR viewer and activity entries, and if no
    /// terminals remain, return to the project screen.
    pub(crate) fn after_close(&mut self) -> Task<Msg> {
        self.pr_viewer
            .open
            .retain(|pr_key, _| self.ws.locate(&SessionKey::pr(pr_key)).is_some());
        self.activity.retain(|s, _| {
            self.ws.terms.contains_key(s) || self.selected.as_ref().is_some_and(|(_, cur)| cur == s)
        });
        self.activity_lru.retain(|s| self.activity.contains_key(s));
        if self.ws.is_empty() && self.screen == Screen::Terminal {
            self.screen = match self.selected.as_ref() {
                Some((p, _)) => Screen::Project(p.clone()),
                None => Screen::Home,
            };
        }
        Task::none()
    }
}
