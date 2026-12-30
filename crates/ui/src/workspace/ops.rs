//! Workspace operations: open, place, close, focus, tabs and arrange presets.

use super::*;

impl Workspace {
    /// Open a session: open already — its tab comes forward; else a tab of the focused group.
    /// With `split`, it goes into a new group beside the focused one (`Zone::beside`).
    /// true: a new terminal.
    pub fn open(
        &mut self,
        project: &ProjectKey,
        session: &SessionKey,
        split: Option<Axis>,
    ) -> bool {
        self.pin(session);
        let Some(focus) = self.focus_at() else {
            // no groups in the focused window: the main window takes the first one
            let (grid, focus) = pane_grid::State::new(Group::new(session.clone()));
            let win = if self.areas.is_empty() {
                Win::Main
            } else {
                self.win
            };
            self.areas.insert(win, Groups { grid, focus });
            self.win = win;
            return self.attach(project, session);
        };
        match (split, self.locate(session)) {
            (Some(axis), _) => self.place(project, session, focus, Zone::beside(axis)),
            (None, Some((at, i))) => {
                self.activate(at, i);
                false
            }
            (None, None) => self.place(project, session, focus, Zone::Center),
        }
    }

    /// Put a session at `zone` of group `to` and focus it: `Center` makes it a tab there, an
    /// edge a new group on that side. Open elsewhere: it moves, its terminal kept; into its own
    /// group, or a lone tab beside itself, it only comes forward. true: a new terminal.
    pub fn place(
        &mut self,
        project: &ProjectKey,
        session: &SessionKey,
        to: At,
        zone: Zone,
    ) -> bool {
        let here = self.locate(session);
        // dropped back on its own place (a plain click on a tab): no move, a preview stays one
        if let (Zone::Tab(at), Some((from, i))) = (zone, here) {
            if from == to && (at == i || at == i + 1) {
                self.activate(to, i);
                return false;
            }
        }
        self.pin(session);
        let Some(target) = self.get(to) else {
            return false;
        };
        let mut at = match zone {
            Zone::Tab(at) => Some(at),
            _ => None,
        };
        if let Some((from, i)) = here {
            let lone = target.tabs.len() == 1;
            if from == to && (zone == Zone::Center || lone) {
                self.activate(to, i);
                return false;
            }
            if from == to {
                at = at.map(|a| if a > i { a - 1 } else { a });
            }
            // `from != to`, or `from` keeps other tabs: `to` survives the detach
            self.detach(from, i);
        }
        let Some(g) = self.area_mut(to.win) else {
            return false;
        };
        match zone.region() {
            None => {
                if let Some(grp) = g.grid.get_mut(to.pane) {
                    let at = at.unwrap_or(grp.active + 1).min(grp.tabs.len());
                    grp.tabs.insert(at, session.clone());
                    grp.active = at;
                    grp.record_active();
                }
                g.focus = to.pane;
            }
            Some(region) => {
                // split anyhow, then `split_with` moves the new pane to the zone's side
                let new = Group::new(session.clone());
                if let Some((new, _)) = g.grid.split(Axis::Vertical, to.pane, new) {
                    g.grid.split_with(to.pane, new, region);
                    g.focus = new;
                }
            }
        }
        self.win = to.win;
        self.attach(project, session)
    }

    /// After a session took its place in a group: its terminal (kept when it had one) and the
    /// cursor follow the focus. true: the terminal is new.
    pub(super) fn attach(&mut self, project: &ProjectKey, session: &SessionKey) -> bool {
        // non-terminal workspace tabs (file browser, PR viewer) have no terminal
        if session.is_tool_tab() {
            self.sync_focus();
            return false;
        }
        let fresh = !self.terms.contains_key(session);
        if fresh {
            let t = TermScreen::new(project.clone(), session.clone());
            self.terms.insert(session.clone(), t);
        }
        self.sync_focus();
        fresh
    }

    /// Take a tab out of its group, keeping its terminal; a group left empty closes, and
    /// with a window's last one its groups go.
    pub(super) fn detach(&mut self, at: At, i: usize) {
        let Some(grp) = self.get_mut(at) else {
            return;
        };
        let gone = grp.tabs.remove(i);
        grp.history.retain(|k| k != &gone);
        if grp.preview.as_ref() == Some(&gone) {
            grp.preview = None;
        }
        if !grp.tabs.is_empty() {
            if i == grp.active {
                if let Some(prev_idx) = grp
                    .history
                    .iter()
                    .rev()
                    .find_map(|k| grp.tabs.iter().position(|t| t == k))
                {
                    grp.active = prev_idx;
                } else if grp.active == grp.tabs.len() {
                    grp.active -= 1;
                }
                grp.record_active();
            } else if grp.active > i {
                grp.active -= 1;
            }
            return;
        }
        self.close_pane(at);
    }

    /// Close a group's pane; a window's last one takes its groups away, and the focus goes to
    /// another window's.
    pub(super) fn close_pane(&mut self, at: At) {
        let Some(g) = self.area_mut(at.win) else {
            return;
        };
        match g.grid.close(at.pane) {
            Some((_, sibling)) => {
                if g.focus == at.pane {
                    g.focus = sibling;
                }
            }
            None => {
                self.areas.remove(&at.win);
                if self.win == at.win {
                    self.win = self.areas.keys().next().copied().unwrap_or_default();
                }
            }
        }
    }

    /// Take a whole group out of its window (to move it to another one).
    pub fn take_group(&mut self, at: At) -> Option<Group> {
        let grp = self.get(at)?.clone();
        self.close_pane(at);
        Some(grp)
    }

    /// A group into a window: its first, or a new one right of its focused group. The window
    /// and the group take the focus.
    pub fn adopt(&mut self, win: Win, grp: Group) {
        match self.areas.get_mut(&win) {
            None => {
                let (grid, focus) = pane_grid::State::new(grp);
                self.areas.insert(win, Groups { grid, focus });
            }
            Some(g) => {
                if let Some((new, _)) = g.grid.split(Axis::Vertical, g.focus, grp) {
                    g.focus = new;
                }
            }
        }
        self.win = win;
        self.sync_focus();
    }

    /// A window's groups back into the main window, as tabs of its focused group (the window
    /// is closing).
    pub fn merge_into_main(&mut self, win: Win) {
        let Some(g) = self.areas.remove(&win) else {
            return;
        };
        let panes: Vec<Pane> = g.grid.iter().map(|(p, _)| *p).collect();
        for p in panes {
            let Some(grp) = g.grid.get(p).cloned() else {
                continue;
            };
            match self
                .area_mut(Win::Main)
                .and_then(|m| m.grid.get_mut(m.focus))
            {
                Some(main) => main.tabs.extend(grp.tabs),
                None => self.adopt(Win::Main, grp),
            }
        }
        if self.win == win {
            self.win = Win::Main;
        }
        self.sync_focus();
    }

    /// A rail click (VS Code's preview): open already — its tab comes forward; else it takes the
    /// focused group's preview tab, closing the session previewed there. true: a new terminal.
    pub fn preview(&mut self, project: &ProjectKey, session: &SessionKey) -> bool {
        if let Some((at, i)) = self.locate(session) {
            self.activate(at, i);
            return false;
        }
        let old = self.group().and_then(|g| g.preview.clone());
        let fresh = self.open(project, session, None);
        if let Some(old) = old {
            self.close_session(&old);
        }
        if let Some(at) = self.focus_at() {
            if let Some(grp) = self.get_mut(at) {
                grp.preview = Some(session.clone());
            }
        }
        fresh
    }

    pub(super) fn groups_mut(&mut self) -> impl Iterator<Item = &mut Group> {
        (self.areas.values_mut()).flat_map(|g| g.grid.iter_mut().map(|(_, grp)| grp))
    }

    /// Keep a session's tab: it stops being its group's preview.
    pub fn pin(&mut self, session: &SessionKey) {
        for grp in self.groups_mut() {
            if grp.preview.as_ref() == Some(session) {
                grp.preview = None;
            }
        }
    }

    /// Move tab `from` to index `to` within group `at`, keeping it active and focused.
    /// Does not touch `grp.preview` (which is keyed by `SessionKey`).
    pub fn reorder_tab(&mut self, at: At, from: usize, to: usize) -> bool {
        let already_focused = self.focus_at() == Some(at);
        let Some(grp) = self.get_mut(at) else {
            return false;
        };
        let len = grp.tabs.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let was_active = grp.active == from;
        let moved = grp.tabs.remove(from);
        grp.tabs.insert(to, moved);
        grp.active = to;
        grp.record_active();
        if !(already_focused && was_active) {
            self.focus(at);
        }
        true
    }

    /// Restore `session` as group `at`'s preview tab if it is still in that group.
    pub fn restore_preview(&mut self, at: At, session: &SessionKey) {
        if let Some(grp) = self.get_mut(at) {
            if grp.tabs.contains(session) {
                grp.preview = Some(session.clone());
            }
        }
    }

    /// Whether a session's tab is a preview.
    pub fn is_preview(&self, session: &SessionKey) -> bool {
        (self.areas.values())
            .flat_map(|g| g.grid.iter())
            .any(|(_, grp)| grp.preview.as_ref() == Some(session))
    }

    /// Close a group's tabs but the `i`th (the agents stay in the daemon).
    pub fn close_others(&mut self, at: At, i: usize) {
        let others: Vec<SessionKey> = (self.get(at))
            .map(|grp| {
                (grp.tabs.iter().enumerate())
                    .filter(|(j, _)| *j != i)
                    .map(|(_, k)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        for k in &others {
            self.close_session(k);
        }
    }

    /// Focus a group, and its window.
    pub fn focus(&mut self, at: At) {
        if let Some(g) = self.area_mut(at.win) {
            if g.grid.get(at.pane).is_some() {
                g.focus = at.pane;
                self.win = at.win;
            }
        }
        self.sync_focus();
    }

    /// A window got the OS focus: its focused group takes the keys.
    pub fn focus_window(&mut self, win: Win) {
        if self.areas.contains_key(&win) {
            self.win = win;
            self.sync_focus();
        }
    }

    /// Bring a group's tab forward and focus the group.
    pub fn activate(&mut self, at: At, i: usize) {
        if let Some(grp) = self.get_mut(at) {
            if i < grp.tabs.len() {
                grp.active = i;
                grp.record_active();
            }
        }
        self.focus(at);
    }

    /// Solid cursor only on the active pane. No `gen` bump: the frame does not use
    /// `focused`, the cursor is built on every draw (`gpu.rs` `cursor`).
    pub fn sync_focus(&mut self) {
        let focused = self.focused_key().cloned();
        for (key, t) in &self.terms {
            t.shared.lock().unwrap().focused = Some(key) == focused.as_ref();
        }
    }

    /// Close a session's tab (the agent stays in the daemon).
    pub fn close_session(&mut self, session: &SessionKey) {
        if let Some((at, i)) = self.locate(session) {
            self.detach(at, i);
            self.terms.remove(session);
            self.sync_focus();
        }
    }

    /// Close a group with all its tabs.
    pub fn close_group(&mut self, at: At) {
        let tabs = self.get(at).map(|grp| grp.tabs.clone()).unwrap_or_default();
        for k in &tabs {
            self.close_session(k);
        }
    }

    /// The project a tab belongs to: its terminal's; the file browser's tab has none, a
    /// placeholder stands in.
    pub fn project_of(&self, key: &SessionKey) -> Option<ProjectKey> {
        match self.terms.get(key) {
            Some(t) => Some(t.project.clone()),
            None => key.is_tool_tab().then(|| ProjectKey::local("")),
        }
    }

    /// The next tab of the focused group.
    pub fn cycle_tab(&mut self, d: i32) {
        let Some(at) = self.focus_at() else {
            return;
        };
        if let Some(grp) = self.get_mut(at) {
            let n = grp.tabs.len() as i32;
            grp.active = (grp.active as i32 + d).rem_euclid(n) as usize;
            grp.record_active();
        }
        self.sync_focus();
    }

    /// Run a layout command (`arrange`) in the focused window.
    pub fn run(&mut self, cmd: crate::arrange::Cmd) {
        use crate::arrange::Cmd;
        let panes = self.panes();
        match cmd {
            Cmd::Arrange(p) => self.arrange(p),
            Cmd::EvenSizes => self.even_sizes(),
            Cmd::Focus(n) => {
                if let Some(&at) = panes.get(n) {
                    self.focus(at);
                }
            }
            Cmd::MoveTab(n) => {
                let Some(key) = self.focused_key().cloned() else {
                    return;
                };
                let Some(project) = self.project_of(&key) else {
                    return;
                };
                // past the last group: a new one right of the focused group
                let (to, zone) = match (panes.get(n), self.focus_at()) {
                    (Some(&at), _) => (at, Zone::Center),
                    (None, Some(f)) => (f, Zone::Right),
                    (None, None) => return,
                };
                self.place(&project, &key, to, zone);
            }
        }
    }

    /// Rebuild the focused window's grid in a preset's shape (`arrange::deal`): tabs keep their
    /// terminals, the focused session stays focused.
    pub(super) fn arrange(&mut self, preset: crate::arrange::Preset) {
        let win = self.win;
        let focused = self.focused_key().cloned();
        let groups: Vec<Group> = (self.panes().iter())
            .filter_map(|at| self.get(*at).cloned())
            .collect();
        if groups.is_empty() {
            return;
        }
        let Some(cfg) = preset.config(crate::arrange::deal(groups, preset.slots())) else {
            return;
        };
        let grid = pane_grid::State::with_configuration(cfg);
        let focus = (grid.iter())
            .find(|(_, grp)| grp.key() == focused.as_ref())
            .or_else(|| grid.iter().next())
            .map(|(p, _)| *p);
        if let Some(focus) = focus {
            self.areas.insert(win, Groups { grid, focus });
        }
        self.sync_focus();
    }

    /// Every split of the focused window at the share of the groups on each side
    /// (`arrange::span`).
    pub(super) fn even_sizes(&mut self) {
        fn walk(n: &pane_grid::Node, out: &mut Vec<(pane_grid::Split, f32)>) {
            if let pane_grid::Node::Split { id, axis, a, b, .. } = n {
                let (wa, wb) = (
                    crate::arrange::span(a, *axis),
                    crate::arrange::span(b, *axis),
                );
                out.push((*id, wa as f32 / (wa + wb) as f32));
                walk(a, out);
                walk(b, out);
            }
        }
        let win = self.win;
        let Some(g) = self.area_mut(win) else {
            return;
        };
        let mut splits = Vec::new();
        walk(g.grid.layout(), &mut splits);
        for (id, ratio) in splits {
            g.grid.resize(id, ratio);
        }
    }
}
