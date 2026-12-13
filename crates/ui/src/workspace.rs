//! Терминалы окна: группы (pane_grid), у каждой свои вкладки, как editor groups в VS Code.
//! Одна сессия открыта не больше чем в одной панели; закрыть панель —
//! только отсоединиться: агент продолжает работать в демоне.

use crate::persist::{SavedNode, SavedTab};
use crate::{Conn, NodeId, ProjectKey, SessionKey};
use iced::widget::pane_grid::{self, Axis, Configuration, Pane};
use protoagent_ui_lib::termw::TermShared;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

mod ops;
mod persist;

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
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
