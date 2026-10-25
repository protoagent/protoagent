//! Терминалы окна: вкладки × панели (pane_grid), как в Warp.
//! Одна сессия открыта не больше чем в одной панели; закрыть панель —
//! только отсоединиться: агент продолжает работать в демоне.

use crate::data::{SavedNode, SavedTab};
use crate::Conn;
use iced::widget::pane_grid::{self, Axis, Configuration, Pane};
use protoagent_ui_lib::termw::TermShared;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct TermScreen {
    pub path: String,
    pub id: String,
    pub shared: Arc<Mutex<TermShared>>,
    pub conn: Conn,
}

impl TermScreen {
    pub fn new(path: String, id: String) -> Self {
        Self {
            path,
            id,
            shared: Arc::new(Mutex::new(TermShared::new(80, 24))),
            conn: Conn::Connecting,
        }
    }
}

pub struct WorkTab {
    /// значение панели — id сессии (ключ в `Workspace::terms`)
    pub grid: pane_grid::State<String>,
    pub focus: Pane,
}

#[derive(Default)]
pub struct Workspace {
    pub terms: HashMap<String, TermScreen>,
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
    pub fn focused_id(&self) -> Option<&str> {
        let t = self.tab()?;
        t.grid.get(t.focus).map(String::as_str)
    }

    pub fn focused(&self) -> Option<&TermScreen> {
        self.terms.get(self.focused_id()?)
    }

    pub fn focused_mut(&mut self) -> Option<&mut TermScreen> {
        let id = self.focused_id()?.to_string();
        self.terms.get_mut(&id)
    }

    /// Где открыта сессия: (вкладка, панель).
    pub fn locate(&self, id: &str) -> Option<(usize, Pane)> {
        self.tabs.iter().enumerate().find_map(|(i, t)| {
            t.grid
                .iter()
                .find(|(_, v)| v.as_str() == id)
                .map(|(p, _)| (i, *p))
        })
    }

    /// Открыть сессию: уже открыта — фокус на неё; `split` — рядом с активной
    /// панелью, иначе новой вкладкой. true — создан новый терминал.
    pub fn open(&mut self, path: &str, id: &str, split: Option<Axis>) -> bool {
        if let Some((tab, pane)) = self.locate(id) {
            self.focus(tab, pane);
            return false;
        }
        self.terms
            .insert(id.to_string(), TermScreen::new(path.into(), id.into()));
        let placed = match (split, self.tabs.get_mut(self.active)) {
            (Some(axis), Some(tab)) => tab
                .grid
                .split(axis, tab.focus, id.to_string())
                .map(|(p, _)| p),
            _ => None,
        };
        match placed {
            Some(pane) => self.focus(self.active, pane),
            None => {
                let (grid, pane) = pane_grid::State::new(id.to_string());
                self.tabs.push(WorkTab { grid, focus: pane });
                self.focus(self.tabs.len() - 1, pane);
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

    /// Сплошной курсор — только у активной панели.
    pub fn sync_focus(&mut self) {
        let focused = self.focused_id().map(String::from);
        for (id, t) in &self.terms {
            let mut s = t.shared.lock().unwrap();
            let on = Some(id) == focused.as_ref();
            if s.focused != on {
                s.focused = on;
                s.gen = s.gen.wrapping_add(1);
            }
        }
    }

    /// Закрыть панель (агент остаётся в демоне). Возвращает id сессии.
    pub fn close_pane(&mut self, tab: usize, pane: Pane) -> Option<String> {
        let t = self.tabs.get_mut(tab)?;
        let id = t.grid.get(pane)?.clone();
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
        self.terms.remove(&id);
        self.sync_focus();
        Some(id)
    }

    pub fn close_tab(&mut self, tab: usize) {
        if tab >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(tab);
        for (_, id) in t.grid.iter() {
            self.terms.remove(id);
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        }
        self.sync_focus();
    }

    pub fn close_id(&mut self, id: &str) {
        if let Some((tab, pane)) = self.locate(id) {
            self.close_pane(tab, pane);
        }
    }

    /// Следующая вкладка того же проекта (`path`); чужие пропускаются.
    pub fn cycle_tab(&mut self, d: i32, path: Option<&str>) {
        let n = self.tabs.len() as i32;
        for k in 1..=n {
            let i = (self.active as i32 + d * k).rem_euclid(n) as usize;
            let t = &self.tabs[i];
            let tp = t.grid.get(t.focus).and_then(|id| self.terms.get(id));
            if path.is_none() || tp.is_some_and(|x| Some(x.path.as_str()) == path) {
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
            .map(|t| SavedTab {
                layout: self.save_node(&t.grid, t.grid.layout()),
                focus: t.grid.get(t.focus).cloned().unwrap_or_default(),
            })
            .collect()
    }

    fn save_node(&self, grid: &pane_grid::State<String>, node: &pane_grid::Node) -> SavedNode {
        match node {
            pane_grid::Node::Pane(p) => {
                let id = grid.get(*p).cloned().unwrap_or_default();
                let path = self
                    .terms
                    .get(&id)
                    .map(|t| t.path.clone())
                    .unwrap_or_default();
                SavedNode::Pane { path, id }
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

    /// Восстановить вкладки; `valid(path, id)` отсекает удалённые задания.
    /// Возвращает открытые (path, id) — для ensure.
    pub fn restore(
        &mut self,
        saved: &[SavedTab],
        active: usize,
        valid: impl Fn(&str, &str) -> bool,
    ) -> Vec<(String, String)> {
        let mut opened = Vec::new();
        for tab in saved {
            let Some(cfg) = self.config(&tab.layout, &valid, &mut opened) else {
                continue;
            };
            let grid = pane_grid::State::with_configuration(cfg);
            let focus = grid
                .iter()
                .find(|(_, v)| **v == tab.focus)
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
        valid: &impl Fn(&str, &str) -> bool,
        opened: &mut Vec<(String, String)>,
    ) -> Option<Configuration<String>> {
        match node {
            SavedNode::Pane { path, id } => {
                if !valid(path, id) || self.terms.contains_key(id) {
                    return None;
                }
                self.terms
                    .insert(id.clone(), TermScreen::new(path.clone(), id.clone()));
                opened.push((path.clone(), id.clone()));
                Some(Configuration::Pane(id.clone()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_split_close_and_restore() {
        let mut ws = Workspace::default();
        assert!(ws.open("/p", "a", None));
        assert!(
            ws.open("/p", "b", Some(Axis::Vertical)),
            "сплит в той же вкладке"
        );
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.focused_id(), Some("b"));
        assert!(ws.open("/p", "c", None), "новая вкладка");
        assert_eq!((ws.tabs.len(), ws.active), (2, 1));
        // повторное открытие — переход, а не дубль
        assert!(!ws.open("/p", "a", None));
        assert_eq!((ws.active, ws.focused_id()), (0, Some("a")));
        assert!(ws.terms["a"].shared.lock().unwrap().focused);
        assert!(!ws.terms["b"].shared.lock().unwrap().focused);

        let saved = ws.save();
        let mut back = Workspace::default();
        let opened = back.restore(&saved, 0, |_, id| id != "c");
        assert_eq!(opened.len(), 2, "c удалено — вкладка пропала");
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.focused_id(), Some("a"));

        // закрыть все панели → вкладок нет
        let (t, p) = ws.locate("c").unwrap();
        ws.close_pane(t, p);
        assert_eq!(ws.tabs.len(), 1);
        ws.close_id("a");
        ws.close_id("b");
        assert!(ws.is_empty() && ws.terms.is_empty());
    }
}
