//! Rail drag-and-drop: reordering sessions within a project and projects in the tree.

use crate::*;

/// Rail drag messages, `Msg::Drag`: press on a row, enter others, release.
#[derive(Debug, Clone)]
pub enum DragMsg {
    /// session drag in the rail: pressed / released over a session
    SessPress(SessionKey),
    SessRelease {
        project: ProjectKey,
        session: SessionKey,
    },
    /// cursor entered a session (during drag, swap immediately)
    SessEnter {
        project: ProjectKey,
        session: SessionKey,
    },
    /// project drag in the rail, like `Sess*`: press on a header, enter another, release
    ProjPress(ProjectKey),
    ProjEnter(ProjectKey),
    ProjExit(ProjectKey),
    ProjRelease(ProjectKey),
}

/// Rail drag and hover state; the resulting order lives in `RailUi::order` / `project_order`.
#[derive(Debug, Default)]
pub struct RailDrag {
    pub sess: Option<SessionKey>,
    /// order already changed during this drag (so release is not a click)
    pub sess_moved: bool,
    /// project header being dragged, the header under the cursor (drop goes before it)
    pub proj: Option<ProjectKey>,
    pub proj_drop: Option<ProjectKey>,
    pub proj_hover: Option<ProjectKey>,
}

/// Rail tree state: session/project ordering, pinned/collapsed/folded sets, tab colors,
/// active drag, and open row menu.
#[derive(Debug, Default)]
pub struct RailUi {
    /// rail tree: manual session order (ids) per project
    pub order: HashMap<ProjectKey, Vec<String>>,
    /// rail tree: manual project order, pinned and collapsed projects
    pub project_order: Vec<ProjectKey>,
    pub pinned: std::collections::BTreeSet<ProjectKey>,
    pub collapsed: std::collections::BTreeSet<ProjectKey>,
    /// rail / history: pipeline runs expanded to show their step sessions (collapsed by default)
    pub expanded_runs: std::collections::BTreeSet<(ProjectKey, String)>,
    /// rail tree: nodes folded to their header (`UiState::folded_nodes`)
    pub folded_nodes: std::collections::BTreeSet<NodeId>,
    /// session key → colour tag (`UiState::tab_colors` stores local entries by bare id)
    pub tab_colors: std::collections::BTreeMap<SessionKey, u8>,
    /// session keys whose colour was cleared locally while waiting for confirmation; value is
    /// `ready_to_clear` (true once a `color: None` watch update proves the clear completed)
    pub tab_colors_cleared: HashMap<SessionKey, bool>,
    pub drag: RailDrag,
    /// assignment whose `⋯` row menu is open
    pub row_menu: Option<(SessionKey, super::MenuAt)>,
    /// project whose `+` quick-launch client strip is open
    pub quick_launch: Option<ProjectKey>,
}

impl App {
    pub(crate) fn handle_drag(&mut self, msg: DragMsg) -> Task<Msg> {
        match msg {
            DragMsg::SessPress(session) => {
                self.rail.drag.sess = Some(session);
                self.rail.drag.sess_moved = false;
                Task::none()
            }
            DragMsg::SessEnter { project, session } => {
                let Some(from) = self.rail.drag.sess.clone().filter(|f| *f != session) else {
                    return Task::none();
                };
                // the rail lists the home card's sessions in the manual order
                let cards = &self.node(&project.node).home.cards;
                let Some(card) = cards.iter().find(|c| c.key() == project) else {
                    return Task::none();
                };
                let mut ids: Vec<String> =
                    data::ordered(&card.assignments, self.rail.order.get(&project))
                        .iter()
                        .map(|a| a.id.clone())
                        .collect();
                // `from` of another project is not in `ids`: no cross-project moves
                if let (Some(i), Some(j), true) = (
                    ids.iter().position(|x| *x == from.id),
                    ids.iter().position(|x| *x == session.id),
                    from.node == project.node,
                ) {
                    let a = ids.remove(i);
                    ids.insert(j, a);
                    if let Some(p) = self.states.get_mut(&project) {
                        p.assignments.sort_by_key(|a| {
                            ids.iter().position(|x| *x == a.id).map_or(0, |i| i + 1)
                        });
                    }
                    // in memory at once, so a background project refresh does not undo it;
                    // to the node on release
                    self.rail.order.insert(project, ids);
                    self.rail.drag.sess_moved = true;
                }
                Task::none()
            }
            DragMsg::SessRelease { project, session } => {
                self.layout.panel_drag = None;
                let Some(from) = self.rail.drag.sess.take() else {
                    return Task::none();
                };
                if self.rail.drag.sess_moved {
                    return match self.rail.order.get(&project) {
                        Some(ids) => self.send_order(project.clone(), ids.clone()),
                        None => Task::none(),
                    };
                }
                if from == session {
                    let open = self.open_click(project, session);
                    return self.handle(open);
                }
                Task::none()
            }
            DragMsg::ProjPress(project) => {
                self.rail.drag.proj = Some(project);
                self.rail.drag.proj_drop = None;
                Task::none()
            }
            DragMsg::ProjEnter(project) => {
                self.rail.drag.proj_hover = Some(project.clone());
                if self.rail.drag.proj.as_ref().is_some_and(|d| *d != project) {
                    self.rail.drag.proj_drop = Some(project);
                }
                Task::none()
            }
            DragMsg::ProjExit(project) => {
                if self.rail.drag.proj_hover.as_ref() == Some(&project) {
                    self.rail.drag.proj_hover = None;
                }
                Task::none()
            }
            DragMsg::ProjRelease(target) => {
                self.rail.drag.proj_drop = None;
                let Some(from) = self.rail.drag.proj.take() else {
                    return Task::none();
                };
                if from == target {
                    return self.handle(Msg::Nav(NavMsg::OpenProject(target)));
                }
                let mut keys: Vec<ProjectKey> = self.rail_cards().iter().map(|c| c.key()).collect();
                keys.retain(|p| *p != from);
                let to = keys.iter().position(|p| *p == target).unwrap_or(keys.len());
                keys.insert(to, from.clone());
                // dropped among pinned projects pins it, among the rest unpins it
                if self.rail.pinned.contains(&target) {
                    self.rail.pinned.insert(from);
                } else {
                    self.rail.pinned.remove(&from);
                }
                self.rail.project_order = keys;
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
        app.local_node().home.cards = cards;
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
            project: ProjectKey::local(path),
            session: SessionKey::local(id),
        };
        let p = ProjectKey::local("/p");
        drag(&mut app, DragMsg::SessPress(SessionKey::local("a")));
        drag(&mut app, enter("/p", "c"));
        assert_eq!(app.rail.order[&p], ["b", "c", "a"]);
        assert!(app.rail.drag.sess_moved, "the release is not a click");
        // moved up, it takes the place of the row it enters
        drag(&mut app, enter("/p", "b"));
        assert_eq!(app.rail.order[&p], ["a", "b", "c"]);
        // a session of another project is not a drop target
        drag(&mut app, enter("/q", "x"));
        assert_eq!(app.rail.order[&p], ["a", "b", "c"]);
        assert!(!app.rail.order.contains_key(&ProjectKey::local("/q")));
    }

    /// A preview tab is kept by input into its feed (a draft) as by keys.
    #[test]
    fn feed_input_keeps_a_preview() {
        let mut app = app(vec![card("/p", &["a"])]);
        let (p, a) = (ProjectKey::local("/p"), SessionKey::local("a"));
        let _ = app.handle(Msg::Session(SessionMsg::Preview {
            project: p,
            session: a.clone(),
        }));
        assert!(app.ws.is_preview(&a));
        let _ = app.handle(Msg::Term(TermMsg::FeedDraft(a.clone(), "hi".into())));
        assert!(!app.ws.is_preview(&a));
    }

    /// A click opens a tab; with Shift held it opens beside the focused pane.
    #[test]
    fn a_shift_click_opens_the_session_beside() {
        let mut app = app(vec![card("/p", &["a", "b", "c"])]);
        let p = ProjectKey::local("/p");
        let click = |app: &mut App, id: &str| {
            let s = SessionKey::local(id);
            drag(app, DragMsg::SessPress(s.clone()));
            drag(
                app,
                DragMsg::SessRelease {
                    project: p.clone(),
                    session: s,
                },
            );
        };
        click(&mut app, "a");
        click(&mut app, "b");
        let grid_len = |app: &App| {
            app.ws
                .area(crate::workspace::Win::Main)
                .map_or(0, |g| g.grid.len())
        };
        assert_eq!(grid_len(&app), 1, "a plain click previews in the group");
        assert_eq!(
            app.ws.group().map(|g| g.tabs.len()),
            Some(1),
            "b replaced a's preview"
        );
        let _ = app.handle(Msg::View(ViewMsg::ModifiersChanged(
            iced::keyboard::Modifiers::SHIFT,
        )));
        click(&mut app, "c");
        assert_eq!(grid_len(&app), 2, "a shift click opens a group beside");
        assert_eq!(app.ws.focused_key(), Some(&SessionKey::local("c")));
    }

    /// Once the node keeps the order, the window drops its own copy and lists the node's.
    #[test]
    fn an_order_the_node_took_leaves_the_window() {
        let mut app = app(vec![card("/p", &["a", "b", "c"])]);
        let p = ProjectKey::local("/p");
        drag(&mut app, DragMsg::SessPress(SessionKey::local("a")));
        drag(
            &mut app,
            DragMsg::SessEnter {
                project: p.clone(),
                session: SessionKey::local("c"),
            },
        );
        let ordered = |app: &mut App, ids: &[&str]| {
            let ids = ids.iter().map(|x| x.to_string()).collect();
            let _ = app.handle(Msg::Session(SessionMsg::Ordered {
                project: p.clone(),
                ids,
            }));
        };
        // the reply to an earlier move does not drop the later one
        ordered(&mut app, &["b", "a", "c"]);
        assert_eq!(app.rail.order[&p], ["b", "c", "a"]);
        ordered(&mut app, &["b", "c", "a"]);
        assert!(!app.rail.order.contains_key(&p));
        let ids: Vec<&str> = (app.local_node().home.cards[0].assignments.iter())
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(ids, ["b", "c", "a"]);
    }

    #[test]
    fn dragging_a_project_drops_it_before_the_target() {
        let mut app = app(vec![card("/a", &[]), card("/b", &[]), card("/c", &[])]);
        let [a, b, c] = ["/a", "/b", "/c"].map(ProjectKey::local);
        drag(&mut app, DragMsg::ProjPress(c.clone()));
        drag(&mut app, DragMsg::ProjEnter(a.clone()));
        assert_eq!(app.rail.drag.proj_drop.as_ref(), Some(&a));
        drag(&mut app, DragMsg::ProjRelease(a.clone()));
        assert_eq!(app.rail.project_order, [c.clone(), a.clone(), b.clone()]);
        assert!(app.rail.drag.proj.is_none() && app.rail.drag.proj_drop.is_none());
        // dropped among pinned projects pins it
        app.rail.pinned.insert(b.clone());
        drag(&mut app, DragMsg::ProjPress(a.clone()));
        drag(&mut app, DragMsg::ProjRelease(b.clone()));
        assert_eq!(app.rail.project_order, [a.clone(), b, c]);
        assert!(app.rail.pinned.contains(&a));
    }
}
