//! Терминалы окна: группы (pane_grid), у каждой свои вкладки, как editor groups в VS Code.
//! Одна сессия открыта не больше чем в одной панели; закрыть панель —
//! только отсоединиться: агент продолжает работать в демоне.

use crate::persist::{SavedNode, SavedTab};
use crate::{Conn, NodeId, ProjectKey, SessionKey};
use iced::widget::pane_grid::{self, Axis, Configuration, Pane};
use protoagent_ui_lib::termw::TermShared;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct TermScreen {
    pub project: ProjectKey,
    pub session: SessionKey,
    pub shared: Arc<Mutex<TermShared>>,
    pub conn: Conn,
    /// the next message of a headless session's feed, as typed
    pub draft: String,
    /// permission questions answered from this pane, by request id
    pub answered: std::collections::HashSet<String>,
    /// tool calls opened or closed by hand in the feed, by tool use id
    pub toggled: std::collections::HashSet<String>,
    /// the models the headless agent offers (its `initialize` reply), asked when the picker
    /// first opens
    pub models: Vec<ModelOpt>,
    /// the model and permission mode set from this pane, until the next turn reports them
    pub model: Option<String>,
    pub mode: Option<String>,
    /// messages sent from this pane the agent has not taken yet: the text and the feed's
    /// length when it was sent (its echo comes after that)
    pub queued: Vec<(String, usize)>,
    /// a file tool's proposed text edited before Allow, by request id
    pub editing: HashMap<String, iced::widget::text_editor::Content>,
    /// "undo file changes from here": the user message's uuid and, once the CLI's dry run
    /// answers, what it would restore
    pub rewind: Option<(String, Option<serde_json::Value>)>,
    /// Stop was pressed and the daemon has not answered yet: a second press sends nothing
    pub stopping: bool,
    /// AskUserQuestion options picked so far: request id -> question text -> labels
    pub picks: HashMap<String, HashMap<String, Vec<String>>>,
}

/// A model of the feed's picker: the CLI's alias (`value`), what it resolves to, its name.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelOpt {
    pub value: String,
    pub resolved: String,
    pub label: String,
}

impl std::fmt::Display for ModelOpt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

impl TermScreen {
    pub fn new(project: ProjectKey, session: SessionKey) -> Self {
        Self {
            project,
            session,
            shared: Arc::new(Mutex::new(TermShared::new(80, 24))),
            conn: Conn::Connecting,
            draft: String::new(),
            answered: Default::default(),
            toggled: Default::default(),
            models: Vec::new(),
            model: None,
            mode: None,
            queued: Vec::new(),
            editing: HashMap::new(),
            rewind: None,
            stopping: false,
            picks: HashMap::new(),
        }
    }
}

/// An editor group: a pane of the grid with its own tabs, one session each (VS Code's).
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// the keys in `Workspace::terms`, in tab order
    pub tabs: Vec<SessionKey>,
    pub active: usize,
    /// the preview tab (VS Code's): the next rail click replaces it; pinned on any other open
    pub preview: Option<SessionKey>,
}

impl Group {
    pub fn new(session: SessionKey) -> Self {
        Group {
            tabs: vec![session],
            active: 0,
            preview: None,
        }
    }

    /// The session the group shows.
    pub fn key(&self) -> Option<&SessionKey> {
        self.tabs.get(self.active)
    }
}

/// Where a session lands on a group (VS Code's drop zones): a tab of it, or a new group on
/// one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Center,
    /// a tab of the group, before its `n`th tab (`tabs.len()`: last)
    Tab(usize),
    Left,
    Right,
    Top,
    Bottom,
}

impl Zone {
    /// The side a split of `axis` puts the new group on (Open to the right / below).
    pub fn beside(axis: Axis) -> Self {
        match axis {
            Axis::Vertical => Zone::Right,
            Axis::Horizontal => Zone::Bottom,
        }
    }

    /// The grid's region of an edge; None for `Center`.
    fn region(self) -> Option<pane_grid::Region> {
        use pane_grid::{Edge, Region};
        Some(Region::Edge(match self {
            Zone::Center | Zone::Tab(_) => return None,
            Zone::Left => Edge::Left,
            Zone::Right => Edge::Right,
            Zone::Top => Edge::Top,
            Zone::Bottom => Edge::Bottom,
        }))
    }
}

/// A window's groups: a pane_grid of them and the focused one.
pub struct Groups {
    pub grid: pane_grid::State<Group>,
    pub focus: Pane,
}

/// A window the groups live in: the main one, or an OS window a group was moved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Win {
    #[default]
    Main,
    Os(iced::window::Id),
}

/// A group's address: pane ids are unique only within one window's grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct At {
    pub win: Win,
    pub pane: Pane,
}

impl At {
    pub fn main(pane: Pane) -> Self {
        At {
            win: Win::Main,
            pane,
        }
    }
}

#[derive(Default)]
pub struct Workspace {
    pub terms: HashMap<SessionKey, TermScreen>,
    /// each window's groups; a window without a session has none
    pub areas: std::collections::BTreeMap<Win, Groups>,
    /// the window whose focused group has the keys
    pub win: Win,
}

impl Workspace {
    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// A window's groups.
    pub fn area(&self, win: Win) -> Option<&Groups> {
        self.areas.get(&win)
    }

    fn area_mut(&mut self, win: Win) -> Option<&mut Groups> {
        self.areas.get_mut(&win)
    }

    /// A group by its address.
    pub fn get(&self, at: At) -> Option<&Group> {
        self.area(at.win)?.grid.get(at.pane)
    }

    fn get_mut(&mut self, at: At) -> Option<&mut Group> {
        self.area_mut(at.win)?.grid.get_mut(at.pane)
    }

    /// The focused group's address.
    pub fn focus_at(&self) -> Option<At> {
        let g = self.area(self.win)?;
        Some(At {
            win: self.win,
            pane: g.focus,
        })
    }

    /// The focused group.
    pub fn group(&self) -> Option<&Group> {
        self.get(self.focus_at()?)
    }

    /// The session of the focused group's active tab.
    pub fn focused_key(&self) -> Option<&SessionKey> {
        self.group()?.key()
    }

    pub fn focused(&self) -> Option<&TermScreen> {
        self.terms.get(self.focused_key()?)
    }

    pub fn focused_mut(&mut self) -> Option<&mut TermScreen> {
        let key = self.focused_key()?.clone();
        self.terms.get_mut(&key)
    }

    /// Where a session is open: (group, tab index), in any window.
    pub fn locate(&self, session: &SessionKey) -> Option<(At, usize)> {
        self.areas.iter().find_map(|(win, g)| {
            g.grid.iter().find_map(|(p, grp)| {
                (grp.tabs.iter()).position(|k| k == session).map(|i| {
                    (
                        At {
                            win: *win,
                            pane: *p,
                        },
                        i,
                    )
                })
            })
        })
    }

    /// The focused window's groups in reading order: left to right, top to bottom.
    pub fn panes(&self) -> Vec<At> {
        self.panes_in(self.win)
    }

    /// Every window's groups: the main window's in reading order, then each other window's.
    pub fn all_panes(&self) -> Vec<At> {
        (self.areas.keys())
            .flat_map(|w| self.panes_in(*w))
            .collect()
    }

    /// A window's groups in reading order.
    pub fn panes_in(&self, win: Win) -> Vec<At> {
        fn walk(n: &pane_grid::Node, win: Win, out: &mut Vec<At>) {
            match n {
                pane_grid::Node::Pane(p) => out.push(At { win, pane: *p }),
                pane_grid::Node::Split { a, b, .. } => {
                    walk(a, win, out);
                    walk(b, win, out);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(g) = self.area(win) {
            walk(g.grid.layout(), win, &mut out);
        }
        out
    }

    /// The sessions on screen: every group's active tab, in every window.
    pub fn shown(&self) -> impl Iterator<Item = &SessionKey> {
        (self.areas.values())
            .flat_map(|g| g.grid.iter())
            .filter_map(|(_, grp)| grp.key())
    }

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
    fn attach(&mut self, project: &ProjectKey, session: &SessionKey) -> bool {
        // the file browser's tab has no terminal
        if session.is_files() {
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
    fn detach(&mut self, at: At, i: usize) {
        let Some(grp) = self.get_mut(at) else {
            return;
        };
        let gone = grp.tabs.remove(i);
        if grp.preview.as_ref() == Some(&gone) {
            grp.preview = None;
        }
        if !grp.tabs.is_empty() {
            if grp.active > i || grp.active == grp.tabs.len() {
                grp.active -= 1;
            }
            return;
        }
        self.close_pane(at);
    }

    /// Close a group's pane; a window's last one takes its groups away, and the focus goes to
    /// another window's.
    fn close_pane(&mut self, at: At) {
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

    fn groups_mut(&mut self) -> impl Iterator<Item = &mut Group> {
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
            }
        }
        self.focus(at);
    }

    /// Сплошной курсор — только у активной панели. No `gen` bump: the frame does not use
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
            None => key.is_files().then(|| ProjectKey::local("")),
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
    fn arrange(&mut self, preset: crate::arrange::Preset) {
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
    fn even_sizes(&mut self) {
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

    // ——— сохранение раскладки (ui.json) ———

    /// The layout as ui.json keeps it: a tab entry per window holding its groups, the main
    /// window's first.
    /// shortcut: other windows' groups come back as tabs of the main window (`restore`), until
    /// windows are reopened at start.
    pub fn save(&self) -> Vec<SavedTab> {
        let focus = self.focused_key();
        (self.areas.values())
            .map(|g| SavedTab {
                layout: self.save_node(&g.grid, g.grid.layout()),
                focus: focus.map(|k| k.id.clone()).unwrap_or_default(),
                focus_node: focus.map(|k| saved_node(&k.node)).unwrap_or_default(),
            })
            .collect()
    }

    fn save_pane(&self, key: &SessionKey) -> SavedNode {
        if key.is_files() {
            return SavedNode::Pane {
                path: String::new(),
                id: key.id.clone(),
                node: String::new(),
                toggled: Vec::new(),
            };
        }
        let t = self.terms.get(key);
        SavedNode::Pane {
            path: t.map(|t| t.project.path.clone()).unwrap_or_default(),
            id: t.map(|t| t.session.id.clone()).unwrap_or_default(),
            node: t.map(|t| saved_node(&t.session.node)).unwrap_or_default(),
            toggled: t.map_or_else(Vec::new, |t| {
                let mut v: Vec<String> = t.toggled.iter().cloned().collect();
                v.sort();
                v
            }),
        }
    }

    fn save_node(&self, grid: &pane_grid::State<Group>, node: &pane_grid::Node) -> SavedNode {
        match node {
            pane_grid::Node::Pane(p) => {
                let grp = grid.get(*p);
                SavedNode::Group {
                    tabs: (grp.iter())
                        .flat_map(|g| &g.tabs)
                        .map(|k| self.save_pane(k))
                        .collect(),
                    active: grp.map_or(0, |g| g.active),
                    preview: grp.and_then(|g| g.preview.as_ref()).map(|k| k.id.clone()),
                }
            }
            pane_grid::Node::Split {
                axis, ratio, a, b, ..
            } => SavedNode::Split {
                vertical: *axis == Axis::Vertical,
                ratio: *ratio,
                a: Box::new(self.save_node(grid, a)),
                b: Box::new(self.save_node(grid, b)),
            },
        }
    }

    /// Восстановить группы; `valid(node, path, id)` отсекает удалённые задания.
    /// The first restorable tab entry gives the layout; the panes of later ones (ui.json of
    /// before groups kept a tab per session) join the focused group as tabs. `active` names
    /// the entry whose focus comes forward. Возвращает открытые сессии — для ensure.
    pub fn restore(
        &mut self,
        saved: &[SavedTab],
        active: usize,
        valid: impl Fn(&NodeId, &str, &str) -> bool,
    ) -> Vec<(ProjectKey, SessionKey)> {
        let mut opened = Vec::new();
        for tab in saved {
            let Some(cfg) = self.config(&tab.layout, &valid, &mut opened) else {
                continue;
            };
            match self.areas.get_mut(&Win::Main) {
                None => {
                    let grid = pane_grid::State::with_configuration(cfg);
                    let focus = (grid.iter())
                        .find(|(_, g)| g.tabs.iter().any(|k| is_saved(k, tab)))
                        .or_else(|| grid.iter().next())
                        .map(|(p, _)| *p);
                    if let Some(focus) = focus {
                        self.areas.insert(Win::Main, Groups { grid, focus });
                    }
                }
                Some(g) => {
                    if let Some(grp) = g.grid.get_mut(g.focus) {
                        grp.tabs.extend(cfg_tabs(cfg));
                    }
                }
            }
        }
        let front = saved.get(active).and_then(|tab| {
            let g = self.area(Win::Main)?;
            g.grid.iter().find_map(|(p, grp)| {
                grp.tabs
                    .iter()
                    .position(|k| is_saved(k, tab))
                    .map(|i| (At::main(*p), i))
            })
        });
        match front {
            Some((p, i)) => self.activate(p, i),
            None => self.sync_focus(),
        }
        opened
    }

    fn config(
        &mut self,
        node: &SavedNode,
        valid: &impl Fn(&NodeId, &str, &str) -> bool,
        opened: &mut Vec<(ProjectKey, SessionKey)>,
    ) -> Option<Configuration<Group>> {
        match node {
            SavedNode::Pane { .. } => {
                let key = self.restore_pane(node, valid, opened)?;
                Some(Configuration::Pane(Group::new(key)))
            }
            SavedNode::Group {
                tabs,
                active,
                preview,
            } => {
                let tabs: Vec<SessionKey> = (tabs.iter())
                    .filter_map(|t| self.restore_pane(t, valid, opened))
                    .collect();
                let active = (*active).min(tabs.len().checked_sub(1)?);
                let preview = (tabs.iter())
                    .find(|k| Some(&k.id) == preview.as_ref())
                    .cloned();
                Some(Configuration::Pane(Group {
                    tabs,
                    active,
                    preview,
                }))
            }
            SavedNode::Split {
                vertical,
                ratio,
                a,
                b,
            } => {
                let (a, b) = (self.config(a, valid, opened), self.config(b, valid, opened));
                // одна сторона пропала (задание удалено) — остаётся другая
                match (a, b) {
                    (Some(a), Some(b)) => Some(Configuration::Split {
                        axis: if *vertical {
                            Axis::Vertical
                        } else {
                            Axis::Horizontal
                        },
                        ratio: *ratio,
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    (a, b) => a.or(b),
                }
            }
        }
    }

    /// One saved session: its terminal, or None when it is gone, open already or not a pane.
    fn restore_pane(
        &mut self,
        node: &SavedNode,
        valid: &impl Fn(&NodeId, &str, &str) -> bool,
        opened: &mut Vec<(ProjectKey, SessionKey)>,
    ) -> Option<SessionKey> {
        let SavedNode::Pane {
            path,
            id,
            node,
            toggled,
        } = node
        else {
            return None;
        };
        // the file browser's tab comes back without a terminal
        if id == crate::ids::FILES_TAB {
            let files = SessionKey::files();
            return self.locate(&files).is_none().then_some(files);
        }
        let node = if node.is_empty() {
            NodeId::local()
        } else {
            NodeId::new(node)
        };
        if !valid(&node, path, id) {
            return None;
        }
        let project = ProjectKey {
            node,
            path: path.clone(),
        };
        let session = project.session(id);
        if self.terms.contains_key(&session) {
            return None;
        }
        let mut t = TermScreen::new(project.clone(), session.clone());
        t.toggled = toggled.iter().cloned().collect();
        self.terms.insert(session.clone(), t);
        opened.push((project, session.clone()));
        Some(session)
    }
}

/// The saved tab entry's focus is this session.
fn is_saved(key: &SessionKey, tab: &SavedTab) -> bool {
    key.id == tab.focus && saved_node(&key.node) == tab.focus_node
}

/// Every session of a configuration, in order.
fn cfg_tabs(cfg: Configuration<Group>) -> Vec<SessionKey> {
    match cfg {
        Configuration::Pane(g) => g.tabs,
        Configuration::Split { a, b, .. } => {
            let mut v = cfg_tabs(*a);
            v.extend(cfg_tabs(*b));
            v
        }
    }
}

/// A node as ui.json keeps it: empty for the local one.
fn saved_node(node: &NodeId) -> String {
    if node.is_local() {
        String::new()
    } else {
        node.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(ws: &Workspace) -> Vec<Vec<&str>> {
        let g = ws.area(Win::Main).expect("a group is open");
        let mut v: Vec<(Pane, Vec<&str>)> = (g.grid.iter())
            .map(|(p, grp)| (*p, grp.tabs.iter().map(|k| k.id.as_str()).collect()))
            .collect();
        v.sort_by_key(|(p, _)| format!("{p:?}"));
        v.into_iter().map(|(_, t)| t).collect()
    }

    /// Dropped tabs: centre joins a group, an edge makes a group on that side, a lone tab
    /// beside itself stays, and the group it left closes when empty.
    #[test]
    fn groups_take_dropped_tabs() {
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        let mut ws = Workspace::default();
        ws.open(&p, &a, None);
        ws.open(&p, &b, None);
        let left = ws.locate(&a).expect("a is open").0;
        // b to the left edge of its own group: a new group left of it
        assert!(!ws.place(&p, &b, left, Zone::Left));
        assert_eq!(tabs(&ws).concat(), ["a", "b"]);
        let g = ws.area(Win::Main).expect("groups");
        let (bp, _) = ws.locate(&b).expect("b is open");
        assert!(matches!(g.grid.layout(), pane_grid::Node::Split { a, .. }
            if matches!(**a, pane_grid::Node::Pane(x) if x == bp.pane)));
        assert_eq!(ws.focused_key(), Some(&b));
        // the lone b beside itself: nothing moves
        assert!(!ws.place(&p, &b, bp, Zone::Bottom));
        assert_eq!(ws.area(Win::Main).expect("groups").grid.len(), 2);
        // b into a's group: its own group closes
        ws.place(&p, &b, left, Zone::Center);
        assert_eq!(tabs(&ws), [vec!["a", "b"]]);
        assert_eq!(ws.focused_key(), Some(&b));
        // a session not open yet: a new terminal on the right edge
        assert!(ws.place(&p, &c, left, Zone::Right));
        assert_eq!(ws.focused_key(), Some(&c));
        assert_eq!(ws.area(Win::Main).expect("groups").grid.len(), 2);
    }

    /// A group moves to another window with its terminals; sessions there are found, focused
    /// and saved; closing that window gives its tabs back to the main one.
    #[test]
    fn groups_move_between_windows() {
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        let mut ws = Workspace::default();
        ws.open(&p, &a, None);
        ws.open(&p, &b, Some(Axis::Vertical));
        ws.open(&p, &c, None);
        let (at, _) = ws.locate(&b).expect("b is open");
        let os = Win::Os(iced::window::Id::unique());
        let grp = ws.take_group(at).expect("b's group");
        ws.adopt(os, grp);
        assert_eq!(ws.panes_in(Win::Main).len(), 1);
        assert_eq!(ws.locate(&c).map(|(at, _)| at.win), Some(os));
        assert_eq!(ws.focused_key(), Some(&c), "the moved group has the focus");
        assert_eq!(ws.terms.len(), 3, "terminals kept");
        ws.focus_window(Win::Main);
        assert_eq!(ws.focused_key(), Some(&a));
        assert_eq!(ws.save().len(), 2, "a tab entry per window");
        assert_eq!(ws.all_panes().len(), 2);
        ws.merge_into_main(os);
        assert_eq!(ws.area(os).map(|_| ()), None);
        let main = ws.area(Win::Main).expect("main");
        let tabs: Vec<&str> = (main.grid.iter())
            .flat_map(|(_, g)| g.tabs.iter().map(|k| k.id.as_str()))
            .collect();
        assert_eq!(tabs, ["a", "b", "c"]);
        // the last tab of a window closes its groups; the focus goes back to main
        let grp = ws.take_group(ws.focus_at().expect("focus")).expect("group");
        ws.adopt(os, grp);
        assert!(ws.area(Win::Main).is_none() && ws.win == os);
        ws.open(&p, &a, None);
        assert_eq!(ws.win, os, "opening goes to the focused window");
    }

    /// Presets rebuild the grid around the same terminals; a tab moves between groups and into
    /// a new one; even sizes share by group count.
    #[test]
    fn layout_commands() {
        use crate::arrange::{Cmd, Preset};
        let p = ProjectKey::local("/p");
        let [a, b, c, d] = ["a", "b", "c", "d"].map(SessionKey::local);
        let mut ws = Workspace::default();
        for k in [&a, &b, &c, &d] {
            ws.open(&p, k, None);
        }
        ws.run(Cmd::Arrange(Preset::Grid));
        assert_eq!(ws.panes().len(), 4);
        assert_eq!(ws.focused_key(), Some(&d), "the focused session stays");
        assert_eq!(ws.terms.len(), 4, "terminals kept");
        ws.run(Cmd::Arrange(Preset::Single));
        assert_eq!(tabs(&ws).concat().len(), 4);
        ws.run(Cmd::MoveTab(1));
        assert_eq!(ws.panes().len(), 2, "past the last group: a new one");
        ws.run(Cmd::Focus(0));
        let first = ws.focused_key().cloned().expect("focused");
        ws.run(Cmd::MoveTab(1));
        assert_eq!(
            ws.locate(&first).map(|(p, _)| p),
            ws.panes().get(1).copied()
        );
        ws.run(Cmd::Arrange(Preset::Columns(3)));
        ws.run(Cmd::EvenSizes);
        let g = ws.area(Win::Main).expect("groups");
        let pane_grid::Node::Split { ratio, .. } = g.grid.layout() else {
            panic!("a split");
        };
        assert!((ratio - 1.0 / 3.0).abs() < 1e-3);
    }

    /// A tab dropped on the strip lands before the tab under it; on its own place nothing moves
    /// and a preview stays one.
    #[test]
    fn tabs_reorder() {
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        let mut ws = Workspace::default();
        for k in [&a, &b] {
            ws.open(&p, k, None);
        }
        ws.preview(&p, &c);
        let (pane, _) = ws.locate(&a).expect("a is open");
        ws.place(&p, &c, pane, Zone::Tab(2));
        assert!(ws.is_preview(&c), "dropped on itself: still a preview");
        ws.place(&p, &c, pane, Zone::Tab(0));
        assert_eq!(tabs(&ws), [vec!["c", "a", "b"]]);
        assert!(!ws.is_preview(&c), "a moved tab is kept");
        ws.place(&p, &c, pane, Zone::Tab(3));
        assert_eq!(tabs(&ws), [vec!["a", "b", "c"]]);
        ws.place(&p, &a, pane, Zone::Tab(2));
        assert_eq!(tabs(&ws), [vec!["b", "a", "c"]]);
        assert_eq!(ws.focused_key(), Some(&a));
    }

    /// Rail clicks share one preview tab; an open, a drag or a double click keeps it; the
    /// preview survives a save; "close others" leaves one tab.
    #[test]
    fn preview_tabs() {
        let p = ProjectKey::local("/p");
        let [a, b, c, d] = ["a", "b", "c", "d"].map(SessionKey::local);
        let mut ws = Workspace::default();
        assert!(ws.preview(&p, &a));
        assert!(ws.preview(&p, &b), "b replaces the previewed a");
        assert_eq!(tabs(&ws), [vec!["b"]]);
        assert!(!ws.terms.contains_key(&a), "a's terminal is closed");
        ws.pin(&b);
        ws.preview(&p, &c);
        assert_eq!(tabs(&ws), [vec!["b", "c"]]);
        assert!(ws.is_preview(&c) && !ws.is_preview(&b));
        assert!(!ws.preview(&p, &b), "open already: only comes forward");
        assert_eq!(ws.focused_key(), Some(&b));
        ws.open(&p, &d, None);
        assert!(!ws.is_preview(&d), "an explicit open is kept");
        let saved = ws.save();
        let mut back = Workspace::default();
        back.restore(&saved, 0, |_, _, _| true);
        assert!(back.is_preview(&c), "the preview survives ui.json");
        let (pane, i) = ws.locate(&d).expect("d is open");
        ws.close_others(pane, i);
        assert_eq!(tabs(&ws), [vec!["d"]]);
    }

    #[test]
    fn groups_open_split_move_and_close() {
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        let mut ws = Workspace::default();
        assert!(ws.open(&p, &a, None));
        assert!(ws.open(&p, &b, None), "a tab of the focused group");
        assert_eq!(tabs(&ws), [vec!["a", "b"]]);
        assert_eq!(ws.focused_key(), Some(&b));
        assert!(ws.open(&p, &c, Some(Axis::Vertical)), "a group beside");
        assert_eq!(tabs(&ws), [vec!["a", "b"], vec!["c"]]);
        assert_eq!(ws.focused_key(), Some(&c));
        // open again: its tab comes forward, nothing doubles
        assert!(!ws.open(&p, &a, None));
        assert_eq!(ws.focused_key(), Some(&a));
        assert!(ws.terms[&a].shared.lock().unwrap().focused);
        assert!(!ws.terms[&c].shared.lock().unwrap().focused);
        assert_eq!(ws.shown().count(), 2);
        // beside: a tab of another group moves into a new group, its terminal kept
        let kept = ws.terms[&b].shared.clone();
        let (cp, _) = ws.locate(&c).unwrap();
        ws.focus(cp);
        assert!(!ws.open(&p, &b, Some(Axis::Horizontal)));
        assert_eq!(tabs(&ws), [vec!["a"], vec!["c"], vec!["b"]]);
        assert!(Arc::ptr_eq(&kept, &ws.terms[&b].shared));
        // the only tab of the focused group does not split from itself
        assert!(!ws.open(&p, &b, Some(Axis::Vertical)));
        assert_eq!(ws.area(Win::Main).unwrap().grid.len(), 3);
        // closing the last tab closes its group; the last group empties the window
        ws.close_session(&b);
        assert_eq!(tabs(&ws), [vec!["a"], vec!["c"]]);
        ws.cycle_tab(1);
        ws.close_session(&a);
        ws.close_session(&c);
        assert!(ws.is_empty() && ws.terms.is_empty());
    }

    #[test]
    fn groups_save_and_restore() {
        let p = ProjectKey::local("/p");
        let gpu = ProjectKey {
            node: NodeId::new("gpu"),
            path: "/r".into(),
        };
        let [a, b] = ["a", "b"].map(SessionKey::local);
        let r = gpu.session("r");
        let mut ws = Workspace::default();
        ws.open(&p, &a, None);
        ws.open(&p, &b, None);
        ws.open(&gpu, &r, Some(Axis::Vertical));
        ws.terms.get_mut(&a).unwrap().toggled = ["t1".to_string()].into();
        let saved = ws.save();
        assert_eq!(
            serde_json::to_value(&saved).unwrap(),
            serde_json::json!([{"layout": {"kind": "split", "vertical": true, "ratio": 0.5,
                "a": {"kind": "group", "active": 1, "tabs": [
                    {"kind": "pane", "path": "/p", "id": "a", "toggled": ["t1"]},
                    {"kind": "pane", "path": "/p", "id": "b"}]},
                "b": {"kind": "group", "active": 0, "tabs": [
                    {"kind": "pane", "path": "/r", "id": "r", "node": "gpu"}]}},
                "focus": "r", "focus_node": "gpu"}])
        );
        let mut back = Workspace::default();
        let opened = back.restore(&saved, 0, |_, _, id| id != "a");
        assert_eq!(opened, [(p.clone(), b.clone()), (gpu.clone(), r.clone())]);
        assert_eq!(tabs(&back), [vec!["b"], vec!["r"]], "a is gone");
        assert_eq!(back.focused_key(), Some(&r));
        let mut again = Workspace::default();
        again.restore(&saved, 0, |_, _, _| true);
        assert!(again.terms[&a].toggled.contains("t1"));
        assert_eq!(again.save(), saved);
    }

    /// ui.json of before groups: a tab per session (some split) becomes the first tab's
    /// layout with the rest as tabs of its focused group; the active tab's focus comes forward.
    #[test]
    fn tabs_of_before_groups_merge() {
        let pane = |id: &str| SavedNode::Pane {
            path: "/p".into(),
            id: id.into(),
            node: String::new(),
            toggled: Vec::new(),
        };
        let tab = |layout, focus: &str| SavedTab {
            layout,
            focus: focus.into(),
            focus_node: String::new(),
        };
        let saved = [
            tab(
                SavedNode::Split {
                    vertical: true,
                    ratio: 0.5,
                    a: Box::new(pane("a")),
                    b: Box::new(pane("b")),
                },
                "b",
            ),
            tab(pane("c"), "c"),
            tab(pane("d"), "d"),
        ];
        let mut ws = Workspace::default();
        assert_eq!(ws.restore(&saved, 1, |_, _, _| true).len(), 4);
        assert_eq!(tabs(&ws), [vec!["a"], vec!["b", "c", "d"]]);
        assert_eq!(ws.focused_key(), Some(&SessionKey::local("c")));
    }
}
