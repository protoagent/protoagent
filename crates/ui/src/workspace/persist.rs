//! Saving the layout to ui.json and restoring it.

use super::*;

impl Workspace {
    /// The layout as ui.json keeps it: a tab entry per window holding its groups, the main
    /// window's first; another window's is marked `window` (`restore` reopens it).
    pub fn save(&self) -> Vec<SavedTab> {
        let focus = self.focused_key();
        (self.areas.iter())
            .map(|(win, g)| SavedTab {
                layout: self.save_node(&g.grid, g.grid.layout()),
                focus: focus.map(|k| k.id.clone()).unwrap_or_default(),
                focus_node: focus.map(|k| saved_node(&k.node)).unwrap_or_default(),
                window: *win != Win::Main,
            })
            .collect()
    }

    pub(super) fn save_pane(&self, key: &SessionKey) -> SavedNode {
        if key.is_tool_tab() {
            return SavedNode::Pane {
                path: String::new(),
                id: key.id.clone(),
                node: if key.is_files() || key.is_settings() {
                    String::new()
                } else {
                    saved_node(&key.node)
                },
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

    pub(super) fn save_node(
        &self,
        grid: &pane_grid::State<Group>,
        node: &pane_grid::Node,
    ) -> SavedNode {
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

    /// Restore groups; `valid(node, path, id)` filters out deleted assignments.
    /// The first restorable tab entry gives the layout; the panes of later ones (ui.json of
    /// before groups kept a tab per session) join the focused group as tabs. `active` names
    /// the entry whose focus comes forward. Returns opened sessions for ensure.
    pub fn restore(
        &mut self,
        saved: &[SavedTab],
        active: usize,
        valid: impl Fn(&NodeId, &str, &str) -> bool,
        mut new_window: impl FnMut() -> Win,
    ) -> Vec<(ProjectKey, SessionKey)> {
        let mut opened = Vec::new();
        for tab in saved {
            let Some(cfg) = self.config(&tab.layout, &valid, &mut opened) else {
                continue;
            };
            if tab.window {
                // an OS window's groups: a new window (`new_window` opens it) takes them
                let grid = pane_grid::State::with_configuration(cfg);
                let focus = grid.iter().next().map(|(p, _)| *p);
                if let Some(focus) = focus {
                    self.areas.insert(new_window(), Groups { grid, focus });
                }
                continue;
            }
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

    pub(super) fn config(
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
                let history = tabs.get(active).cloned().into_iter().collect();
                Some(Configuration::Pane(Group {
                    tabs,
                    active,
                    preview,
                    history,
                }))
            }
            SavedNode::Split {
                vertical,
                ratio,
                a,
                b,
            } => {
                let (a, b) = (self.config(a, valid, opened), self.config(b, valid, opened));
                // One side is gone (assignment deleted) — keep the other.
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
    pub(super) fn restore_pane(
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
        // the file browser's tab comes back without a terminal; PR, Settings and Config tabs are ephemeral
        if id == crate::ids::FILES_TAB {
            let files = SessionKey::files();
            return self.locate(&files).is_none().then_some(files);
        }
        if id.starts_with(crate::ids::PR_TAB_PREFIX)
            || id == crate::ids::SETTINGS_TAB
            || id.starts_with(crate::ids::CONFIG_TAB_PREFIX)
        {
            return None;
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
pub(super) fn is_saved(key: &SessionKey, tab: &SavedTab) -> bool {
    key.id == tab.focus && saved_node(&key.node) == tab.focus_node
}

/// Every session of a configuration, in order.
pub(super) fn cfg_tabs(cfg: Configuration<Group>) -> Vec<SessionKey> {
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
pub(super) fn saved_node(node: &NodeId) -> String {
    if node.is_local() {
        String::new()
    } else {
        node.to_string()
    }
}
