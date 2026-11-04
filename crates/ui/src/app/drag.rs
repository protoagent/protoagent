//! Rail drag-and-drop: reordering sessions within a project and projects in the tree.

use crate::*;

/// Rail drag messages, `Msg::Drag`: press on a row, enter others, release.
#[derive(Debug, Clone)]
pub enum DragMsg {
    /// перетаскивание сессии в левой панели: нажали / отпустили над сессией
    SessPress(String),
    SessRelease {
        path: String,
        id: String,
    },
    /// курсор вошёл на сессию (во время переноса — сразу меняем местами)
    SessEnter {
        path: String,
        id: String,
    },
    SessExit(String),
    /// project drag in the rail, like `Sess*`: press on a header, enter another, release
    ProjPress(String),
    ProjEnter(String),
    ProjExit(String),
    ProjRelease(String),
}

/// Rail drag and hover state; the resulting order lives in `App::order` / `project_order`.
#[derive(Debug, Default)]
pub struct RailDrag {
    pub sess: Option<String>,
    /// за этот перенос порядок уже менялся (тогда отпускание — не клик)
    pub sess_moved: bool,
    pub sess_hover: Option<String>,
    /// project header being dragged, the header under the cursor (drop goes before it)
    pub proj: Option<String>,
    pub proj_drop: Option<String>,
    pub proj_hover: Option<String>,
}

impl App {
    pub(crate) fn handle_drag(&mut self, msg: DragMsg) -> Task<Msg> {
        match msg {
            DragMsg::SessPress(id) => {
                self.drag.sess = Some(id);
                self.drag.sess_moved = false;
                Task::none()
            }
            DragMsg::SessExit(id) => {
                if self.drag.sess_hover.as_deref() == Some(id.as_str()) {
                    self.drag.sess_hover = None;
                }
                Task::none()
            }
            DragMsg::SessEnter { path, id } => {
                self.drag.sess_hover = Some(id.clone());
                let Some(from) = self.drag.sess.clone().filter(|f| *f != id) else {
                    return Task::none();
                };
                // the rail lists the home card's sessions in the manual order
                let Some(card) = self.home.cards.iter().find(|c| c.path == path) else {
                    return Task::none();
                };
                let mut ids: Vec<String> = data::ordered(&card.assignments, self.order.get(&path))
                    .iter()
                    .map(|a| a.id.clone())
                    .collect();
                // `from` of another project is not in `ids`: no cross-project moves
                if let (Some(i), Some(j)) = (
                    ids.iter().position(|x| *x == from),
                    ids.iter().position(|x| *x == id),
                ) {
                    let a = ids.remove(i);
                    ids.insert(j, a);
                    if let Some(p) = self.states.get_mut(&path) {
                        p.assignments.sort_by_key(|a| {
                            ids.iter().position(|x| *x == a.id).map_or(0, |i| i + 1)
                        });
                    }
                    // в памяти сразу — чтобы фоновое обновление проекта не откатило; на диск при отпускании
                    self.order.insert(path, ids);
                    self.drag.sess_moved = true;
                }
                Task::none()
            }
            DragMsg::SessRelease { path, id } => {
                self.panel_drag = None;
                let Some(from) = self.drag.sess.take() else {
                    return Task::none();
                };
                if self.drag.sess_moved {
                    data::save_ui_state(&self.ui_state());
                    return Task::none();
                }
                if from == id {
                    return self.update(Msg::OpenTerminal { path, id });
                }
                Task::none()
            }
            DragMsg::ProjPress(path) => {
                self.drag.proj = Some(path);
                self.drag.proj_drop = None;
                Task::none()
            }
            DragMsg::ProjEnter(path) => {
                self.drag.proj_hover = Some(path.clone());
                if self.drag.proj.as_ref().is_some_and(|d| *d != path) {
                    self.drag.proj_drop = Some(path);
                }
                Task::none()
            }
            DragMsg::ProjExit(path) => {
                if self.drag.proj_hover.as_ref() == Some(&path) {
                    self.drag.proj_hover = None;
                }
                Task::none()
            }
            DragMsg::ProjRelease(target) => {
                self.drag.proj_drop = None;
                let Some(from) = self.drag.proj.take() else {
                    return Task::none();
                };
                if from == target {
                    return self.update(Msg::OpenProject(target));
                }
                let mut paths: Vec<String> =
                    self.rail_cards().iter().map(|c| c.path.clone()).collect();
                paths.retain(|p| *p != from);
                let to = paths
                    .iter()
                    .position(|p| *p == target)
                    .unwrap_or(paths.len());
                paths.insert(to, from.clone());
                // dropped among pinned projects pins it, among the rest unpins it
                if self.pinned.contains(&target) {
                    self.pinned.insert(from);
                } else {
                    self.pinned.remove(&from);
                }
                self.project_order = paths;
                Task::none()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(path: &str, ids: &[&str]) -> data::HomeCard {
        data::HomeCard {
            path: path.into(),
            assignments: ids
                .iter()
                .map(|id| Assignment {
                    id: (*id).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn app(cards: Vec<data::HomeCard>) -> App {
        let mut app = App::default();
        app.home.cards = cards;
        app
    }

    // `handle`, not `update`: update saves a changed UiState to the real ui.json
    fn drag(app: &mut App, m: DragMsg) {
        let _ = app.handle(Msg::Drag(m));
    }

    #[test]
    fn dragging_a_session_reorders_its_project_only() {
        let mut app = app(vec![card("/p", &["a", "b", "c"]), card("/q", &["x"])]);
        let enter = |path: &str, id: &str| DragMsg::SessEnter {
            path: path.into(),
            id: id.into(),
        };
        drag(&mut app, DragMsg::SessPress("a".into()));
        drag(&mut app, enter("/p", "c"));
        assert_eq!(app.order["/p"], ["b", "c", "a"]);
        assert!(app.drag.sess_moved, "the release is not a click");
        // moved up, it takes the place of the row it enters
        drag(&mut app, enter("/p", "b"));
        assert_eq!(app.order["/p"], ["a", "b", "c"]);
        // a session of another project is not a drop target
        drag(&mut app, enter("/q", "x"));
        assert_eq!(app.order["/p"], ["a", "b", "c"]);
        assert!(!app.order.contains_key("/q"));
    }

    #[test]
    fn dragging_a_project_drops_it_before_the_target() {
        let mut app = app(vec![card("/a", &[]), card("/b", &[]), card("/c", &[])]);
        drag(&mut app, DragMsg::ProjPress("/c".into()));
        drag(&mut app, DragMsg::ProjEnter("/a".into()));
        assert_eq!(app.drag.proj_drop.as_deref(), Some("/a"));
        drag(&mut app, DragMsg::ProjRelease("/a".into()));
        assert_eq!(app.project_order, ["/c", "/a", "/b"]);
        assert!(app.drag.proj.is_none() && app.drag.proj_drop.is_none());
        // dropped among pinned projects pins it
        app.pinned.insert("/b".into());
        drag(&mut app, DragMsg::ProjPress("/a".into()));
        drag(&mut app, DragMsg::ProjRelease("/b".into()));
        assert_eq!(app.project_order, ["/a", "/b", "/c"]);
        assert!(app.pinned.contains("/a"));
    }
}
