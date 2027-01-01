//! Groups and their tabs: switching, closing, resizing, dragging and splitting.

use crate::workspace::{At, Win, Zone};
use crate::*;

use std::sync::Arc;

/// Width in pixels of each auto-scroll trigger zone at the edges of an overflowing tab strip.
const STRIP_EDGE_ZONE: f32 = 36.0;
/// Scroll step in pixels per auto-scroll tick while dragging inside [`STRIP_EDGE_ZONE`].
const STRIP_EDGE_STEP_PX: f32 = 18.0;

/// Original position and preview state of the tab being dragged, for `Escape`-to-cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabDragOrigin {
    pub pane: At,
    pub index: usize,
    pub was_preview: bool,
}

/// Active tab currently armed/dragged from a strip together with its original position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DraggedTab {
    pub key: SessionKey,
    pub origin: TabDragOrigin,
}

/// Active edge auto-scroll state while dragging over an overflowing tab strip.
#[derive(Debug, Clone)]
pub struct StripEdgeScroll {
    pub layout: Arc<crate::strip::Layout>,
    pub local_x: f32,
    pub delta_px: f32,
}

/// Active pointer drag inside a specific tab strip (and its optional edge auto-scroll).
#[derive(Debug, Clone)]
pub struct StripDragState {
    pub pane: At,
    pub edge_scroll: Option<StripEdgeScroll>,
}

/// The tab strips' pointer state: a tab being dragged (armed by a press on it), the zone under
/// the cursor, a tab's open menu, and live strip-reorder tracking.
#[derive(Debug, Default)]
pub struct TabDrag {
    pub(crate) tab: Option<DraggedTab>,
    pub over: Option<(At, Zone)>,
    /// the tab whose right-click menu is open
    pub menu: Option<(At, usize)>,
    /// the cursor in the window while a session is dragged: its ghost follows it
    pub at: Option<(iced::window::Id, iced::Point)>,
    /// active drag inside a strip; `Some` hides the floating drag ghost and holds edge auto-scroll
    pub(crate) strip: Option<StripDragState>,
    /// bumped on every live reorder or external preview slot change to reject stale layouts
    pub(crate) layout_gen: u64,
}

impl TabDrag {
    /// The tab strip the cursor is currently dragging inside, if any.
    pub(crate) fn in_strip(&self) -> Option<At> {
        self.strip.as_ref().map(|s| s.pane)
    }

    /// Whether edge auto-scroll is currently active on an overflowing tab strip.
    pub(crate) fn has_edge_scroll(&self) -> bool {
        self.strip.as_ref().is_some_and(|s| s.edge_scroll.is_some())
    }

    /// Stops any active edge auto-scroll without clearing the rest of the drag state.
    pub(crate) fn stop_edge_scroll(&mut self) {
        if let Some(strip) = self.strip.as_mut() {
            strip.edge_scroll = None;
        }
    }

    /// Clears all active drag state (leaving `menu` untouched) and bumps `layout_gen`.
    pub fn clear_drag(&mut self) {
        self.tab = None;
        self.over = None;
        self.at = None;
        self.strip = None;
        self.layout_gen = self.layout_gen.wrapping_add(1);
    }
}

/// Partition of a group's tabs into visible strip slots and parked offline remote tabs.
/// Local tabs never park: local daemon outages use their own banner (`Fleet::live`).
pub(crate) struct StripTabs {
    /// Original indices into `Group::tabs` shown in the strip (live tabs + active tab).
    pub visible: Vec<usize>,
    /// Inactive tabs on unreachable remote nodes hidden behind the trailing `N offline` pill.
    pub parked_count: usize,
    /// Distinct unreachable remote nodes represented in `parked_count`, in tab order.
    pub parked_nodes: Vec<NodeId>,
}

impl App {
    /// Whether a tab's backing node is considered live for strip parking and cycling.
    /// Delegates to `Fleet::live` so local daemon restarts never park local tabs.
    pub(crate) fn tab_is_live(&self, key: &SessionKey) -> bool {
        self.fl.fleet.live(&key.node)
    }

    /// Computes visible strip tab indices and parked offline remote tab metadata in one pass.
    pub(crate) fn strip_tabs(&self, grp: &crate::workspace::Group) -> StripTabs {
        let mut visible = Vec::with_capacity(grp.tabs.len());
        let mut parked_count = 0usize;
        let mut parked_nodes: Vec<NodeId> = Vec::new();
        for (i, k) in grp.tabs.iter().enumerate() {
            if i == grp.active || self.tab_is_live(k) {
                visible.push(i);
            } else {
                parked_count += 1;
                if !parked_nodes.contains(&k.node) {
                    parked_nodes.push(k.node.clone());
                }
            }
        }
        StripTabs {
            visible,
            parked_count,
            parked_nodes,
        }
    }

    fn visible_active_slot(&self, pane: At) -> usize {
        self.ws.get(pane).map_or(0, |grp| {
            self.strip_tabs(grp)
                .visible
                .iter()
                .position(|&i| i == grp.active)
                .unwrap_or(0)
        })
    }

    pub(in crate::app) fn ensure_live_active_tab(&mut self, at: At) {
        let fallback_live = self.ws.get(at).and_then(|grp| {
            let active_offline = grp
                .tabs
                .get(grp.active)
                .is_some_and(|k| !self.tab_is_live(k));
            if !active_offline {
                return None;
            }
            grp.tabs
                .iter()
                .enumerate()
                .filter(|(_, k)| self.tab_is_live(k))
                .min_by_key(|(i, _)| i.abs_diff(grp.active))
                .map(|(i, _)| i)
        });
        if let Some(live_idx) = fallback_live {
            self.ws.activate(at, live_idx);
        }
    }

    /// The session being dragged onto the groups: a tab, or a rail row.
    pub(crate) fn dragged(&self) -> Option<&SessionKey> {
        self.tab_drag
            .tab
            .as_ref()
            .map(|t| &t.key)
            .or(self.rail.drag.sess.as_ref())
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
    /// bring a tab forward without arming a drag (e.g. hidden-tab overflow counters)
    ActivateTab(At, usize),
    /// the cursor entered / left a group's drop zone while a session is dragged
    DropHover(At, Zone),
    DropLeave(At, Zone),
    /// released over a drop zone
    Drop(At, Zone),
    /// pointer moved inside a tab strip while dragging a session
    StripDrag {
        pane: At,
        layout: Arc<crate::strip::Layout>,
        offset: f32,
        local_x: f32,
        layout_gen: u64,
    },
    /// pointer left a tab strip while dragging a session
    StripLeave(At),
    /// pointer released over a tab strip while dragging a session
    StripRelease(At),
    /// periodic tick driving edge auto-scroll on an overflowing tab strip
    StripAutoScroll,
    /// Escape pressed while dragging a tab: restore origin and preview state
    CancelDrag,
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
                self.tab_drag.clear_drag();
                if let Some(key) = self.ws.focused_key().cloned() {
                    let origin = TabDragOrigin {
                        pane,
                        index: self.ws.get(pane).map_or(i, |g| g.active),
                        was_preview: self.ws.is_preview(&key),
                    };
                    self.tab_drag.tab = Some(DraggedTab { key, origin });
                }
                self.unfocus_for_pane(prev.as_ref())
            }
            PaneMsg::ActivateTab(pane, i) => {
                let prev = self.ws.focused_key().cloned();
                self.tab_drag.menu = None;
                self.ws.activate(pane, i);
                self.tab_drag.clear_drag();
                self.unfocus_for_pane(prev.as_ref())
            }
            PaneMsg::DropHover(pane, zone) => {
                if !matches!(zone, Zone::Tab(_)) {
                    self.tab_drag.strip = None;
                }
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
            PaneMsg::Drop(pane, zone) => self.commit_tab_drop(pane, zone),
            PaneMsg::StripDrag {
                pane,
                mut layout,
                offset,
                local_x,
                layout_gen,
            } => {
                if layout_gen != self.tab_drag.layout_gen {
                    // Still keep `edge_scroll` synced with the latest pointer X so a concurrent
                    // `StripAutoScroll` bump cannot leave auto-scrolling stuck after the cursor
                    // returns to the interior of the strip.
                    let active_slot = self.visible_active_slot(pane);
                    if let Some(strip) = self.tab_drag.strip.as_mut().filter(|s| s.pane == pane) {
                        if let Some(es) = strip.edge_scroll.as_mut() {
                            let cur_offset = self.strips.offset(&pane, &es.layout, active_slot);
                            match es.layout.edge_scroll_delta(
                                cur_offset,
                                local_x,
                                STRIP_EDGE_ZONE,
                                STRIP_EDGE_STEP_PX,
                            ) {
                                Some(delta_px) => {
                                    es.local_x = local_x;
                                    es.delta_px = delta_px;
                                }
                                None => strip.edge_scroll = None,
                            }
                        }
                    }
                    return Task::none();
                }
                self.apply_strip_drag(pane, &mut layout, offset, local_x);
                Task::none()
            }
            PaneMsg::StripLeave(pane) => {
                if self.tab_drag.strip.as_ref().is_some_and(|s| s.pane == pane) {
                    self.tab_drag.strip = None;
                }
                if matches!(self.tab_drag.over, Some((p, Zone::Tab(_))) if p == pane) {
                    self.tab_drag.over = None;
                    self.tab_drag.layout_gen = self.tab_drag.layout_gen.wrapping_add(1);
                }
                Task::none()
            }
            PaneMsg::StripRelease(pane) => {
                if let Some((p, z @ Zone::Tab(_))) = self.tab_drag.over {
                    if p == pane {
                        return self.commit_tab_drop(pane, z);
                    }
                }
                self.tab_drag.clear_drag();
                self.rail.drag.sess = None;
                self.layout.panel_drag = None;
                Task::none()
            }
            PaneMsg::StripAutoScroll => {
                let Some((pane, mut es)) = self
                    .tab_drag
                    .strip
                    .as_mut()
                    .and_then(|s| s.edge_scroll.take().map(|es| (s.pane, es)))
                else {
                    return Task::none();
                };
                if self.dragged().is_none() {
                    return Task::none();
                }
                let active_slot = self.visible_active_slot(pane);
                let alive = self.ws.all_panes();
                self.strips
                    .scroll(pane, &es.layout, active_slot, es.delta_px, |p| {
                        alive.contains(p)
                    });
                let new_offset = self.strips.offset(&pane, &es.layout, active_slot);
                self.apply_strip_drag(pane, &mut es.layout, new_offset, es.local_x);
                Task::none()
            }
            PaneMsg::CancelDrag => {
                if let Some(DraggedTab {
                    key: session,
                    origin,
                }) = self.tab_drag.tab.take()
                {
                    if let Some((cur_pane, cur_idx)) = self.ws.locate(&session) {
                        if cur_pane == origin.pane && cur_idx != origin.index {
                            self.ws.reorder_tab(origin.pane, cur_idx, origin.index);
                        }
                        if origin.was_preview {
                            self.ws.restore_preview(origin.pane, &session);
                        }
                    }
                }
                self.tab_drag.clear_drag();
                self.rail.drag.sess = None;
                self.layout.panel_drag = None;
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
                // Close any open tab menu so virtualization cannot strand it offscreen.
                self.tab_drag.menu = None;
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
                self.tab_drag.menu = None;
                let target = self
                    .ws
                    .focus_at()
                    .and_then(|at| self.ws.get(at).map(|grp| (at, grp)))
                    .and_then(|(at, grp)| {
                        let live: Vec<usize> = grp
                            .tabs
                            .iter()
                            .enumerate()
                            .filter_map(|(i, k)| self.tab_is_live(k).then_some(i))
                            .collect();
                        if live.len() > 1 {
                            let pos = live.iter().position(|&i| i == grp.active);
                            let next_idx = match pos {
                                Some(p) => {
                                    live[(p as i32 + d).rem_euclid(live.len() as i32) as usize]
                                }
                                None if d >= 0 => live[0],
                                None => *live.last()?,
                            };
                            Some((at, next_idx))
                        } else if live.len() == 1
                            && grp
                                .tabs
                                .get(grp.active)
                                .is_some_and(|k| !self.tab_is_live(k))
                        {
                            Some((at, live[0]))
                        } else {
                            None
                        }
                    });
                if let Some((at, next_idx)) = target {
                    self.ws.activate(at, next_idx);
                } else {
                    self.ws.cycle_tab(d);
                }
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
                // non-terminal workspace tabs (file browser, PR viewer, settings, config) have no agent to detach
                if let Some(tool) = session.as_ref().filter(|s| s.is_tool_tab()) {
                    if tool.is_settings() {
                        return self.close_settings_tab();
                    }
                    let closed_pane = self.ws.locate(tool).map(|(at, _)| at);
                    if let Some(pr_key) = tool.pr_key() {
                        self.pr_viewer.open.remove(&pr_key);
                        self.tab_pr_zooms.remove(&pr_key);
                    }
                    self.ws.close_session(tool);
                    if let Some(at) = closed_pane {
                        self.ensure_live_active_tab(at);
                    }
                    return self.after_close();
                }
                if let Some(session) = session.filter(|s| !s.is_tool_tab()) {
                    if !self.ws.terms.contains_key(&session)
                        && self
                            .runs
                            .feed
                            .as_ref()
                            .is_some_and(|t| t.session == session)
                    {
                        self.runs.feed = None;
                        return Task::none();
                    }
                    let closed_pane = self.ws.locate(&session).map(|(at, _)| at);
                    let name = self.name_of(&session);
                    self.ws.close_session(&session);
                    if let Some(at) = closed_pane {
                        self.ensure_live_active_tab(at);
                    }
                    self.push_event(
                        &format!("{name}: detached — keeps running in the daemon"),
                        Some(session),
                    );
                }
                self.after_close()
            }
        }
    }

    fn commit_tab_drop(&mut self, pane: At, zone: Zone) -> Task<Msg> {
        let dragged = self
            .tab_drag
            .tab
            .take()
            .map(|t| t.key)
            .or_else(|| self.rail.drag.sess.take());
        self.tab_drag.clear_drag();
        self.layout.panel_drag = None;
        let Some(session) = dragged else {
            return Task::none();
        };
        let project = match self.ws.project_of(&session) {
            Some(p) => p,
            None => match self.find(&session).map(|(p, _)| p.key()).or_else(|| {
                self.node(&session.node)
                    .home
                    .cards
                    .iter()
                    .find(|c| c.assignments.iter().any(|a| a.id == session.id))
                    .map(data::HomeCard::key)
            }) {
                Some(p) => p,
                None => return Task::none(),
            },
        };
        let zone = match zone {
            Zone::Tab(slot) => match self.ws.get(pane) {
                Some(grp) => {
                    let strip = self.strip_tabs(grp);
                    let raw = strip.visible.get(slot).copied().unwrap_or(grp.tabs.len());
                    Zone::Tab(raw)
                }
                None => zone,
            },
            other => other,
        };
        if self.ws.place(&project, &session, pane, zone) {
            return self.attached(project, session);
        }
        Task::none()
    }

    fn apply_strip_drag(
        &mut self,
        pane: At,
        layout: &mut Arc<crate::strip::Layout>,
        offset: f32,
        local_x: f32,
    ) {
        let Some(dragged) = self.tab_drag.tab.as_ref().map(|t| &t.key).or(self
            .rail
            .drag
            .sess
            .as_ref())
        else {
            self.tab_drag.strip = None;
            return;
        };
        let Some(visible) = self.ws.get(pane).map(|g| self.strip_tabs(g).visible) else {
            self.tab_drag.clear_drag();
            return;
        };
        let vis_len = visible.len();
        let content_x = local_x + offset;
        let mut layout_matches_next_view = true;

        match self.ws.locate(dragged) {
            Some((from_pane, cur)) if from_pane == pane => {
                if self.tab_drag.over.is_some() {
                    self.tab_drag.over = None;
                }
                if layout.tab_count() != vis_len {
                    self.tab_drag.strip = Some(StripDragState {
                        pane,
                        edge_scroll: None,
                    });
                    return;
                }
                let Some(cur_slot) = visible.iter().position(|&idx| idx == cur) else {
                    self.tab_drag.strip = Some(StripDragState {
                        pane,
                        edge_scroll: None,
                    });
                    return;
                };
                let target_slot = layout.reorder_target(cur_slot, content_x);
                if target_slot != cur_slot {
                    let target = visible[target_slot];
                    if self.ws.reorder_tab(pane, cur, target) {
                        self.ws.pin(dragged);
                        Arc::make_mut(layout).move_tab(cur_slot, target_slot);
                        self.strips.sync_active(pane, layout, target_slot);
                        self.tab_drag.layout_gen = self.tab_drag.layout_gen.wrapping_add(1);
                    }
                }
            }
            _ => {
                let previewing_here =
                    matches!(self.tab_drag.over, Some((p, Zone::Tab(_))) if p == pane);
                if previewing_here {
                    if let Some((_, Zone::Tab(cur_slot))) = self.tab_drag.over {
                        if layout.tab_count() != vis_len + 1 {
                            self.tab_drag.strip = Some(StripDragState {
                                pane,
                                edge_scroll: None,
                            });
                            return;
                        }
                        let next_slot = layout.reorder_target(cur_slot, content_x);
                        if next_slot != cur_slot {
                            self.tab_drag.over = Some((pane, Zone::Tab(next_slot)));
                            Arc::make_mut(layout).move_tab(cur_slot, next_slot);
                            self.tab_drag.layout_gen = self.tab_drag.layout_gen.wrapping_add(1);
                        }
                    }
                } else {
                    if layout.tab_count() != vis_len {
                        self.tab_drag.strip = Some(StripDragState {
                            pane,
                            edge_scroll: None,
                        });
                        return;
                    }
                    let slot = layout.insert_slot(content_x);
                    self.tab_drag.over = Some((pane, Zone::Tab(slot)));
                    self.tab_drag.layout_gen = self.tab_drag.layout_gen.wrapping_add(1);
                    // Wait for the next view with the spliced preview tab before auto-scrolling.
                    layout_matches_next_view = false;
                }
            }
        }

        let edge_scroll = if layout_matches_next_view {
            let active_slot = self.visible_active_slot(pane);
            let cur_offset = self.strips.offset(&pane, layout, active_slot);
            layout
                .edge_scroll_delta(cur_offset, local_x, STRIP_EDGE_ZONE, STRIP_EDGE_STEP_PX)
                .map(|delta_px| StripEdgeScroll {
                    layout: Arc::clone(layout),
                    local_x,
                    delta_px,
                })
        } else {
            None
        };
        self.tab_drag.strip = Some(StripDragState { pane, edge_scroll });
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
        if self.ws.locate(&SessionKey::settings()).is_none() {
            self.keys.rebinding = None;
            self.keys.note = None;
            if let Some(back) = self.settings_return.take() {
                if self.ws.is_empty() && self.screen == Screen::Terminal {
                    self.screen = back;
                    return Task::none();
                }
            }
        }
        if self.ws.is_empty() && self.screen == Screen::Terminal {
            self.screen = match self.selected.as_ref() {
                Some((p, _)) => Screen::Project(p.clone()),
                None => Screen::Home,
            };
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strip::Layout;

    fn app_with_card(path: &str, ids: &[&str]) -> App {
        let mut app = App::default();
        app.local_node().home.cards.push(data::HomeCard {
            path: path.into(),
            assignments: ids
                .iter()
                .map(|id| Assignment {
                    id: (*id).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        app
    }

    fn equal_layout(width: f32, tab_w: f32, count: usize) -> Arc<Layout> {
        let edges = (0..=count).map(|i| i as f32 * tab_w).collect();
        Arc::new(Layout {
            name: tab_w,
            edges,
            width,
        })
    }

    fn tab_ids(app: &App, pane: At) -> Vec<&str> {
        app.ws
            .get(pane)
            .expect("pane exists")
            .tabs
            .iter()
            .map(|k| k.id.as_str())
            .collect()
    }

    #[test]
    fn intra_group_drag_reorders_live_pins_on_move_and_rejects_stale_gen() {
        let mut app = app_with_card("/p", &["a", "b", "c"]);
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        app.ws.open(&p, &a, None);
        app.ws.open(&p, &b, None);
        app.ws.preview(&p, &c);
        let (pane, _) = app.ws.locate(&a).expect("pane");

        // Press preview tab `c` (index 2); moving without crossing a midpoint leaves it preview.
        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 2)));
        let gen0 = app.tab_drag.layout_gen;
        let lay = equal_layout(300.0, 100.0, 3);
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: Arc::clone(&lay),
            offset: 0.0,
            local_x: 220.0,
            layout_gen: gen0,
        }));
        assert_eq!(tab_ids(&app, pane), ["a", "b", "c"]);
        assert!(app.ws.is_preview(&c));

        // Drag left past midpoint of `a` (50.0) -> `c` moves to index 0 and is pinned.
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: Arc::clone(&lay),
            offset: 0.0,
            local_x: 40.0,
            layout_gen: gen0,
        }));
        assert_eq!(tab_ids(&app, pane), ["c", "a", "b"]);
        assert_eq!(app.ws.focused_key(), Some(&c));
        assert!(!app.ws.is_preview(&c));
        let gen1 = app.tab_drag.layout_gen;
        assert_ne!(gen1, gen0);

        // Stale gen event with the old layout is ignored.
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: lay,
            offset: 0.0,
            local_x: 260.0,
            layout_gen: gen0,
        }));
        assert_eq!(tab_ids(&app, pane), ["c", "a", "b"]);

        // Fresh gen moves right past midpoint of `b` (250.0) -> back to index 2.
        let updated = equal_layout(300.0, 100.0, 3);
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: updated,
            offset: 0.0,
            local_x: 260.0,
            layout_gen: gen1,
        }));
        assert_eq!(tab_ids(&app, pane), ["a", "b", "c"]);
    }

    #[test]
    fn cancel_drag_restores_origin_and_preview_state() {
        let mut app = app_with_card("/p", &["a", "b", "c"]);
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        app.ws.open(&p, &a, None);
        app.ws.open(&p, &b, None);
        app.ws.preview(&p, &c);
        let (pane, _) = app.ws.locate(&a).expect("pane");

        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 2)));
        let layout_gen = app.tab_drag.layout_gen;
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: equal_layout(300.0, 100.0, 3),
            offset: 0.0,
            local_x: 40.0,
            layout_gen,
        }));
        assert_eq!(tab_ids(&app, pane), ["c", "a", "b"]);
        assert!(!app.ws.is_preview(&c));

        let _ = app.handle(Msg::Pane(PaneMsg::CancelDrag));
        assert_eq!(tab_ids(&app, pane), ["a", "b", "c"]);
        assert!(app.ws.is_preview(&c), "preview restored on Escape");
        assert!(app.dragged().is_none());
        assert!(app.tab_drag.in_strip().is_none());
    }

    #[test]
    fn cross_group_drag_previews_slot_keeps_source_alive_and_commits_on_release() {
        let mut app = app_with_card("/p", &["a", "b", "c"]);
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        app.ws.open(&p, &a, None);
        app.ws.open(&p, &b, None);
        app.ws.open(&p, &c, Some(pane_grid::Axis::Vertical));
        let (left, _) = app.ws.locate(&a).expect("left");
        let (right, _) = app.ws.locate(&c).expect("right");

        // Drag lone tab `c` from right onto left's strip at x=120 (slot 1 between a and b).
        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(right, 0)));
        let gen0 = app.tab_drag.layout_gen;
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane: left,
            layout: equal_layout(300.0, 100.0, 2),
            offset: 0.0,
            local_x: 120.0,
            layout_gen: gen0,
        }));
        assert_eq!(app.tab_drag.over, Some((left, Zone::Tab(1))));
        assert_eq!(app.tab_drag.in_strip(), Some(left));
        // Source single-tab pane stays alive until drop commits.
        assert_eq!(app.ws.locate(&c), Some((right, 0)));
        assert_eq!(app.ws.panes().len(), 2);

        // Next frame has spliced preview (len + 1 = 3). Sweep left past midpoint of slot 0 (50.0).
        let gen1 = app.tab_drag.layout_gen;
        assert_ne!(gen1, gen0);
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane: left,
            layout: equal_layout(300.0, 100.0, 3),
            offset: 0.0,
            local_x: 30.0,
            layout_gen: gen1,
        }));
        assert_eq!(app.tab_drag.over, Some((left, Zone::Tab(0))));
        assert_eq!(app.ws.locate(&c), Some((right, 0)));

        // Release commits `c` at slot 0 and closes the empty right pane.
        let _ = app.handle(Msg::Pane(PaneMsg::StripRelease(left)));
        assert_eq!(tab_ids(&app, left), ["c", "a", "b"]);
        assert_eq!(app.ws.panes().len(), 1);
        assert!(app.dragged().is_none());
    }

    #[test]
    fn rail_session_drops_at_previewed_strip_slot() {
        let mut app = app_with_card("/p", &["a", "b", "c"]);
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        app.ws.open(&p, &a, None);
        app.ws.open(&p, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");

        let _ = app.handle(Msg::Drag(DragMsg::SessPress(c.clone())));
        let layout_gen = app.tab_drag.layout_gen;
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: equal_layout(300.0, 100.0, 2),
            offset: 0.0,
            local_x: 120.0,
            layout_gen,
        }));
        assert_eq!(app.tab_drag.over, Some((pane, Zone::Tab(1))));
        let _ = app.handle(Msg::Pane(PaneMsg::StripRelease(pane)));
        assert_eq!(tab_ids(&app, pane), ["a", "c", "b"]);
        assert!(app.ws.terms.contains_key(&c));
        assert!(app.dragged().is_none());
    }

    #[test]
    fn overflowing_strip_auto_scrolls_and_stops_at_max_offset() {
        let mut app = app_with_card("/p", &["a", "b", "c", "d", "e", "f"]);
        let p = ProjectKey::local("/p");
        for id in ["a", "b", "c", "d", "e", "f"] {
            app.ws.open(&p, &SessionKey::local(id), None);
        }
        let (pane, _) = app.ws.locate(&SessionKey::local("a")).expect("pane");
        let lay = equal_layout(300.0, 100.0, 6); // content 600, max_offset 300

        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 0)));
        let layout_gen = app.tab_drag.layout_gen;
        // Drag near right edge (local_x=290 in 300px viewport)
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: Arc::clone(&lay),
            offset: 0.0,
            local_x: 290.0,
            layout_gen,
        }));
        assert!(app.tab_drag.has_edge_scroll());
        assert_eq!(app.ws.get(pane).expect("pane").active, 2);

        // Pump auto-scroll until max_offset is reached
        for _ in 0..30 {
            let _ = app.handle(Msg::Pane(PaneMsg::StripAutoScroll));
        }
        let active = app.ws.get(pane).expect("pane").active;
        assert_eq!(app.strips.offset(&pane, &lay, active), 300.0);
        assert_eq!(active, 5);
        assert_eq!(tab_ids(&app, pane), ["b", "c", "d", "e", "f", "a"]);
        assert!(
            !app.tab_drag.has_edge_scroll(),
            "stops scrolling at max_offset"
        );
    }

    #[test]
    fn stale_strip_drag_updates_and_stops_edge_scroll() {
        let mut app = app_with_card("/p", &["a", "b", "c", "d", "e", "f"]);
        let p = ProjectKey::local("/p");
        for id in ["a", "b", "c", "d", "e", "f"] {
            app.ws.open(&p, &SessionKey::local(id), None);
        }
        let (pane, _) = app.ws.locate(&SessionKey::local("a")).expect("pane");
        let lay = equal_layout(300.0, 100.0, 6);

        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 0)));
        let gen0 = app.tab_drag.layout_gen;
        // Move to right edge -> triggers reorder (bumps layout_gen) and starts edge_scroll.
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: Arc::clone(&lay),
            offset: 0.0,
            local_x: 290.0,
            layout_gen: gen0,
        }));
        assert!(app.tab_drag.has_edge_scroll());
        assert_ne!(app.tab_drag.layout_gen, gen0);

        // Scroll one tick so left edge also becomes scrollable.
        let _ = app.handle(Msg::Pane(PaneMsg::StripAutoScroll));
        let active = app.ws.get(pane).expect("pane").active;
        let offset_after_tick = app.strips.offset(&pane, &lay, active);
        assert!(offset_after_tick > 0.0);

        // Stale event moving to the opposite (left) edge updates delta_px direction.
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: Arc::clone(&lay),
            offset: 0.0,
            local_x: 10.0,
            layout_gen: gen0,
        }));
        let delta = app
            .tab_drag
            .strip
            .as_ref()
            .and_then(|s| s.edge_scroll.as_ref())
            .expect("edge scroll stays active on left edge")
            .delta_px;
        assert!(delta < 0.0, "expected leftward scroll delta, got {delta}");

        // Stale event returning to the center clears edge_scroll immediately.
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: Arc::clone(&lay),
            offset: 0.0,
            local_x: 150.0,
            layout_gen: gen0,
        }));
        assert!(!app.tab_drag.has_edge_scroll());
        let active_before = app.ws.get(pane).expect("pane").active;
        let offset_before = app.strips.offset(&pane, &lay, active_before);
        let _ = app.handle(Msg::Pane(PaneMsg::StripAutoScroll));
        assert_eq!(app.strips.offset(&pane, &lay, active_before), offset_before);
    }

    #[test]
    fn activate_tab_switches_without_arming_drag() {
        let mut app = app_with_card("/p", &["a", "b"]);
        let p = ProjectKey::local("/p");
        let [a, b] = ["a", "b"].map(SessionKey::local);
        app.ws.open(&p, &a, None);
        app.ws.open(&p, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");

        let _ = app.handle(Msg::Pane(PaneMsg::ActivateTab(pane, 0)));
        assert_eq!(app.ws.focused_key(), Some(&a));
        assert!(app.dragged().is_none());
        assert!(app.tab_drag.in_strip().is_none());
    }

    #[test]
    fn escape_cancels_rail_session_drag_over_strip() {
        let mut app = app_with_card("/p", &["a", "b", "c"]);
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        app.ws.open(&p, &a, None);
        app.ws.open(&p, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");

        let _ = app.handle(Msg::Drag(DragMsg::SessPress(c.clone())));
        let layout_gen = app.tab_drag.layout_gen;
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: equal_layout(300.0, 100.0, 2),
            offset: 0.0,
            local_x: 120.0,
            layout_gen,
        }));
        assert_eq!(app.dragged(), Some(&c));
        assert_eq!(app.tab_drag.over, Some((pane, Zone::Tab(1))));
        assert_eq!(app.tab_drag.in_strip(), Some(pane));

        let esc = keyboard::Key::Named(keyboard::key::Named::Escape);
        let task = app.handle(Msg::KeyInput(
            esc.clone(),
            esc,
            keyboard::Modifiers::empty(),
            None,
        ));
        assert_eq!(task.units(), 1, "Escape emits CancelDrag");
        let _ = app.handle(Msg::Pane(PaneMsg::CancelDrag));
        assert!(app.rail.drag.sess.is_none());
        assert!(app.dragged().is_none());
        assert!(app.tab_drag.over.is_none());
        assert!(app.tab_drag.in_strip().is_none());
    }

    fn add_offline_gpu(app: &mut App) -> ProjectKey {
        use protoagent_core::client::nodes::{Node, NodeState};
        let gpu = NodeId::new("gpu");
        app.fl.fleet.nodes.push(crate::fleet::Remote {
            node: Node {
                id: "gpu".into(),
                host: "192.168.31.181".into(),
                socket: "/s".into(),
                label: "GPU box".into(),
                icon: "cpu".into(),
            },
            state: NodeState::Offline {
                error: "No route to host".into(),
                last_seen: 0,
            },
            latency_ms: 0,
            machine: None,
            seen: 0,
            busy: false,
            last_polled: None,
            last_machine_rev: None,
        });
        ProjectKey {
            node: gpu,
            path: "/rp".into(),
        }
    }

    #[test]
    fn strip_tabs_parks_inactive_offline_tabs() {
        let mut app = app_with_card("/p", &["a", "b"]);
        let gp = add_offline_gpu(&mut app);
        let lp = ProjectKey::local("/p");
        let [a, b] = ["a", "b"].map(SessionKey::local);
        let r1 = gp.session("r1");
        app.ws.open(&gp, &r1, None);
        app.ws.open(&lp, &a, None);
        app.ws.open(&lp, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");
        let grp = app.ws.get(pane).expect("grp");
        let strip = app.strip_tabs(grp);
        assert_eq!(strip.visible, vec![1, 2]);
        assert_eq!(strip.parked_count, 1);
        assert_eq!(strip.parked_nodes, vec![NodeId::new("gpu")]);
        // When the offline tab itself is active, it stays visible so PaneHold renders.
        app.ws.activate(pane, 0);
        let grp = app.ws.get(pane).expect("grp");
        let strip = app.strip_tabs(grp);
        assert_eq!(strip.visible, vec![0, 1, 2]);
        assert_eq!(strip.parked_count, 0);
        assert!(strip.parked_nodes.is_empty());
    }

    #[test]
    fn local_daemon_down_never_parks_local_tabs() {
        let mut app = app_with_card("/p", &["a", "b"]);
        app.local_node().ok = false;
        let lp = ProjectKey::local("/p");
        let [a, b] = ["a", "b"].map(SessionKey::local);
        app.ws.open(&lp, &a, None);
        app.ws.open(&lp, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");
        let grp = app.ws.get(pane).expect("grp");
        let strip = app.strip_tabs(grp);
        assert_eq!(strip.visible, vec![0, 1]);
        assert_eq!(strip.parked_count, 0);
        assert!(strip.parked_nodes.is_empty());
    }

    #[test]
    fn cycle_tab_skips_parked_offline_tabs() {
        let mut app = app_with_card("/p", &["a", "b"]);
        let gp = add_offline_gpu(&mut app);
        let lp = ProjectKey::local("/p");
        let [a, b] = ["a", "b"].map(SessionKey::local);
        let r1 = gp.session("r1");
        app.ws.open(&lp, &a, None);
        app.ws.open(&gp, &r1, None);
        app.ws.open(&lp, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");
        app.ws.activate(pane, 0);
        let _ = app.handle(Msg::Pane(PaneMsg::CycleTab(1)));
        assert_eq!(app.ws.focused_key(), Some(&b));
        let _ = app.handle(Msg::Pane(PaneMsg::CycleTab(-1)));
        assert_eq!(app.ws.focused_key(), Some(&a));
    }

    #[test]
    fn close_live_tab_lands_on_nearest_live_tab_not_offline() {
        let mut app = app_with_card("/p", &["a", "b"]);
        let gp = add_offline_gpu(&mut app);
        let lp = ProjectKey::local("/p");
        let [a, b] = ["a", "b"].map(SessionKey::local);
        let r1 = gp.session("r1");
        app.ws.open(&lp, &a, None);
        app.ws.open(&gp, &r1, None);
        app.ws.open(&lp, &b, None);
        let _ = app.handle(Msg::Pane(PaneMsg::Close(Some(b))));
        assert_eq!(app.ws.focused_key(), Some(&a));
    }

    #[test]
    fn strip_drag_reorders_live_tabs_with_parked_offline_tabs() {
        let mut app = app_with_card("/p", &["a", "b"]);
        let gp = add_offline_gpu(&mut app);
        let lp = ProjectKey::local("/p");
        let [a, b] = ["a", "b"].map(SessionKey::local);
        let r1 = gp.session("r1");
        app.ws.open(&gp, &r1, None);
        app.ws.open(&lp, &a, None);
        app.ws.open(&lp, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");
        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 1)));
        let layout_gen = app.tab_drag.layout_gen;
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: equal_layout(200.0, 100.0, 2),
            offset: 0.0,
            local_x: 160.0,
            layout_gen,
        }));
        assert_eq!(tab_ids(&app, pane), vec!["r1", "b", "a"]);
    }

    #[test]
    fn rail_drop_onto_strip_maps_slot_with_parked_offline_tabs() {
        let mut app = app_with_card("/p", &["a", "b", "c"]);
        let gp = add_offline_gpu(&mut app);
        let lp = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        let r1 = gp.session("r1");
        app.ws.open(&gp, &r1, None);
        app.ws.open(&lp, &a, None);
        app.ws.open(&lp, &b, None);
        let (pane, _) = app.ws.locate(&a).expect("pane");

        let _ = app.handle(Msg::Drag(DragMsg::SessPress(c.clone())));
        let layout_gen = app.tab_drag.layout_gen;
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane,
            layout: equal_layout(200.0, 100.0, 2),
            offset: 0.0,
            local_x: 120.0,
            layout_gen,
        }));
        assert_eq!(app.tab_drag.over, Some((pane, Zone::Tab(1))));
        let _ = app.handle(Msg::Pane(PaneMsg::StripRelease(pane)));
        assert_eq!(tab_ids(&app, pane), vec!["r1", "a", "c", "b"]);
    }
}
