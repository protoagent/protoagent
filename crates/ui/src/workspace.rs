//! Терминалы окна: вкладки × панели (pane_grid), как в Warp.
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

pub struct WorkTab {
    /// the pane's session (the key in `Workspace::terms`)
    pub grid: pane_grid::State<SessionKey>,
    pub focus: Pane,
}

#[derive(Default)]
pub struct Workspace {
    pub terms: HashMap<SessionKey, TermScreen>,
    pub tabs: Vec<WorkTab>,
    pub active: usize,
}

impl Workspace {
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn tab(&self) -> Option<&WorkTab> {
        self.tabs.get(self.active)
    }

    /// Сессия в активной панели активной вкладки.
    pub fn focused_key(&self) -> Option<&SessionKey> {
        let t = self.tab()?;
        t.grid.get(t.focus)
    }

    pub fn focused(&self) -> Option<&TermScreen> {
        self.terms.get(self.focused_key()?)
    }

    pub fn focused_mut(&mut self) -> Option<&mut TermScreen> {
        let key = self.focused_key()?.clone();
        self.terms.get_mut(&key)
    }

    /// Где открыта сессия: (вкладка, панель).
    pub fn locate(&self, session: &SessionKey) -> Option<(usize, Pane)> {
        self.tabs.iter().enumerate().find_map(|(i, t)| {
            t.grid
                .iter()
                .find(|(_, v)| *v == session)
                .map(|(p, _)| (i, *p))
        })
    }

    /// Открыть сессию: уже открыта — фокус на неё; `split` — рядом с активной
    /// панелью, иначе новой вкладкой. true — создан новый терминал.
    /// With `split`, a session open in another pane moves beside the active one; its
    /// terminal (and connection) is kept.
    pub fn open(
        &mut self,
        project: &ProjectKey,
        session: &SessionKey,
        split: Option<Axis>,
    ) -> bool {
        let fresh = self.locate(session).is_none();
        if let Some((tab, pane)) = self.locate(session) {
            let focused = self.tabs.get(self.active).map(|t| (self.active, t.focus));
            if split.is_none() || focused == Some((tab, pane)) || !self.detach(tab, pane) {
                self.focus(tab, pane);
                return false;
            }
        } else {
            self.terms.insert(
                session.clone(),
                TermScreen::new(project.clone(), session.clone()),
            );
        }
        let placed = match (split, self.tabs.get_mut(self.active)) {
            (Some(axis), Some(tab)) => tab
                .grid
                .split(axis, tab.focus, session.clone())
                .map(|(p, _)| p),
            _ => None,
        };
        match placed {
            Some(pane) => self.focus(self.active, pane),
            None => {
                let (grid, pane) = pane_grid::State::new(session.clone());
                self.tabs.push(WorkTab { grid, focus: pane });
                self.focus(self.tabs.len() - 1, pane);
            }
        }
        fresh
    }

    /// Take a pane out of its tab, keeping its terminal; a tab left empty closes.
    /// false: it is the active tab's only pane (nothing to put it beside).
    fn detach(&mut self, tab: usize, pane: Pane) -> bool {
        let Some(t) = self.tabs.get_mut(tab) else {
            return false;
        };
        match t.grid.close(pane) {
            Some((_, sibling)) => {
                if t.focus == pane {
                    t.focus = sibling;
                }
            }
            None if tab == self.active => return false,
            None => {
                self.tabs.remove(tab);
                if self.active > tab {
                    self.active -= 1;
                }
            }
        }
        true
    }

    pub fn focus(&mut self, tab: usize, pane: Pane) {
        if let Some(t) = self.tabs.get_mut(tab) {
            t.focus = pane;
            self.active = tab;
        }
        self.sync_focus();
    }

    /// Сплошной курсор — только у активной панели. No `gen` bump: the frame does not use
    /// `focused`, the cursor is built on every draw (`gpu.rs` `cursor`).
    pub fn sync_focus(&mut self) {
        let focused = self.focused_key().cloned();
        for (key, t) in &self.terms {
            t.shared.lock().unwrap().focused = Some(key) == focused.as_ref();
        }
    }

    /// Закрыть панель (агент остаётся в демоне). Возвращает сессию панели.
    pub fn close_pane(&mut self, tab: usize, pane: Pane) -> Option<SessionKey> {
        let t = self.tabs.get_mut(tab)?;
        let key = t.grid.get(pane)?.clone();
        match t.grid.close(pane) {
            Some((_, sibling)) => {
                t.focus = sibling;
            }
            None => {
                // последняя панель — закрывается вкладка
                self.tabs.remove(tab);
                if self.active >= self.tabs.len() {
                    self.active = self.tabs.len().saturating_sub(1);
                }
            }
        }
        self.terms.remove(&key);
        self.sync_focus();
        Some(key)
    }

    pub fn close_tab(&mut self, tab: usize) {
        if tab >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(tab);
        for (_, key) in t.grid.iter() {
            self.terms.remove(key);
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        }
        self.sync_focus();
    }

    pub fn close_session(&mut self, session: &SessionKey) {
        if let Some((tab, pane)) = self.locate(session) {
            self.close_pane(tab, pane);
        }
    }

    /// Следующая вкладка того же проекта; чужие пропускаются.
    pub fn cycle_tab(&mut self, d: i32, project: Option<&ProjectKey>) {
        let n = self.tabs.len() as i32;
        for k in 1..=n {
            let i = (self.active as i32 + d * k).rem_euclid(n) as usize;
            let t = &self.tabs[i];
            let tp = t.grid.get(t.focus).and_then(|key| self.terms.get(key));
            if project.is_none() || tp.is_some_and(|x| Some(&x.project) == project) {
                self.active = i;
                break;
            }
        }
        self.sync_focus();
    }

    // ——— сохранение раскладки (ui.json) ———

    pub fn save(&self) -> Vec<SavedTab> {
        self.tabs
            .iter()
            .map(|t| {
                let focus = t.grid.get(t.focus);
                SavedTab {
                    layout: self.save_node(&t.grid, t.grid.layout()),
                    focus: focus.map(|k| k.id.clone()).unwrap_or_default(),
                    focus_node: focus.map(|k| saved_node(&k.node)).unwrap_or_default(),
                }
            })
            .collect()
    }

    fn save_node(&self, grid: &pane_grid::State<SessionKey>, node: &pane_grid::Node) -> SavedNode {
        match node {
            pane_grid::Node::Pane(p) => {
                let t = grid.get(*p).and_then(|key| self.terms.get(key));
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

    /// Восстановить вкладки; `valid(node, path, id)` отсекает удалённые задания.
    /// Возвращает открытые сессии — для ensure.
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
            let grid = pane_grid::State::with_configuration(cfg);
            let focus = grid
                .iter()
                .find(|(_, v)| v.id == tab.focus && saved_node(&v.node) == tab.focus_node)
                .or_else(|| grid.iter().next())
                .map(|(p, _)| *p);
            if let Some(focus) = focus {
                self.tabs.push(WorkTab { grid, focus });
            }
        }
        self.active = active.min(self.tabs.len().saturating_sub(1));
        self.sync_focus();
        opened
    }

    fn config(
        &mut self,
        node: &SavedNode,
        valid: &impl Fn(&NodeId, &str, &str) -> bool,
        opened: &mut Vec<(ProjectKey, SessionKey)>,
    ) -> Option<Configuration<SessionKey>> {
        match node {
            SavedNode::Pane {
                path,
                id,
                node,
                toggled,
            } => {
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
                Some(Configuration::Pane(session))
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

    #[test]
    fn open_split_close_and_restore() {
        let p = ProjectKey::local("/p");
        let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
        let mut ws = Workspace::default();
        assert!(ws.open(&p, &a, None));
        assert!(
            ws.open(&p, &b, Some(Axis::Vertical)),
            "сплит в той же вкладке"
        );
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.focused_key(), Some(&b));
        assert!(ws.open(&p, &c, None), "новая вкладка");
        assert_eq!((ws.tabs.len(), ws.active), (2, 1));
        // повторное открытие — переход, а не дубль
        assert!(!ws.open(&p, &a, None));
        assert_eq!((ws.active, ws.focused_key()), (0, Some(&a)));
        assert!(ws.terms[&a].shared.lock().unwrap().focused);
        assert!(!ws.terms[&b].shared.lock().unwrap().focused);

        ws.terms
            .get_mut(&a)
            .unwrap()
            .toggled
            .insert("tool-1".into());
        let saved = ws.save();
        // ui.json keeps the (path, id) panes of before the keys
        assert_eq!(
            serde_json::to_value(&saved[1]).unwrap(),
            serde_json::json!({"layout": {"kind": "pane", "path": "/p", "id": "c"}, "focus": "c"})
        );
        let mut back = Workspace::default();
        let opened = back.restore(&saved, 0, |_, _, id| id != "c");
        assert_eq!(opened, [(p.clone(), a.clone()), (p.clone(), b.clone())]);
        assert_eq!(back.tabs.len(), 1, "c удалено — вкладка пропала");
        assert_eq!(back.focused_key(), Some(&a));
        assert!(back.terms[&a].toggled.contains("tool-1"), "folds come back");
        assert_eq!(back.save(), saved[..1]);

        // open beside: a session of another tab moves into the active one, terminal kept
        let moved = ws.terms[&c].shared.clone();
        assert!(!ws.open(&p, &c, Some(Axis::Vertical)));
        assert_eq!((ws.tabs.len(), ws.active), (1, 0), "c's tab closed");
        assert_eq!(ws.tabs[0].grid.len(), 3);
        assert_eq!(ws.focused_key(), Some(&c));
        assert!(Arc::ptr_eq(&moved, &ws.terms[&c].shared));
        // the focused pane itself does not split from itself
        assert!(!ws.open(&p, &c, Some(Axis::Vertical)));
        assert_eq!(ws.tabs[0].grid.len(), 3);
        let (t, pane) = ws.locate(&c).unwrap();
        ws.close_pane(t, pane);
        assert!(ws.open(&p, &c, None));
        assert_eq!(ws.tabs.len(), 2);

        // a node's pane keeps its node; the local one writes none (the format of before)
        let gpu = ProjectKey {
            node: NodeId::new("gpu"),
            path: "/r".into(),
        };
        let r = gpu.session("r");
        assert!(!ws.open(&p, &c, None), "back to c's tab");
        assert!(ws.open(&gpu, &r, Some(Axis::Horizontal)));
        let saved = ws.save();
        assert_eq!(
            serde_json::to_value(&saved[1]).unwrap(),
            serde_json::json!({"layout": {"kind": "split", "vertical": false, "ratio": 0.5,
                "a": {"kind": "pane", "path": "/p", "id": "c"},
                "b": {"kind": "pane", "path": "/r", "id": "r", "node": "gpu"}},
                "focus": "r", "focus_node": "gpu"})
        );
        let mut back = Workspace::default();
        let opened = back.restore(&saved, 1, |_, _, _| true);
        assert!(opened.contains(&(gpu.clone(), r.clone())));
        assert_eq!(back.focused_key(), Some(&r));
        ws.close_session(&r);

        // закрыть все панели → вкладок нет
        let (t, pane) = ws.locate(&c).unwrap();
        ws.close_pane(t, pane);
        assert_eq!(ws.tabs.len(), 1);
        ws.close_session(&a);
        ws.close_session(&b);
        assert!(ws.is_empty() && ws.terms.is_empty());
    }
}
