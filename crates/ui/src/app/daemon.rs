//! Daemon state: what each node provides (`NodeView`), the periodic file tick, pushed session
//! list, daemon start/restart, index sync.

use super::Gh;
use crate::*;
use std::collections::BTreeMap;

/// Daemon messages, `Msg::Daemon`.
#[derive(Debug, Clone)]
pub enum DaemonMsg {
    /// the periodic file poll
    Tick,
    /// session list pushed by a node's daemon watch; None — the daemon is unreachable
    Sessions(NodeId, Option<Vec<protoagent_protocol::SessionInfo>>),
    HomeLoaded(NodeId, HomeData),
    Start,
    Restart,
    Ready(Result<String, String>),
}

/// What one node's daemon provides. A node that fails greys out only what it serves: every
/// field here is that node's last answer. Its daemon is `Daemon::for_node` of its id.
#[derive(Default)]
pub struct NodeView {
    /// project cards and the daemon's health
    pub home: HomeData,
    /// the last session list from the node's watch
    pub sessions: Vec<protoagent_protocol::SessionInfo>,
    /// the node's sessions for `dot_status` of any of its projects' sessions (the rail shows
    /// them all)
    pub live: ProjectState,
    /// the daemon answers (watch, health, start)
    pub ok: bool,
    /// the daemon runs an old build
    pub stale: bool,
    /// ready sessions already looked at, by session id (`UiState::seen_ready`)
    pub seen_ready: BTreeMap<String, String>,
    /// the baseline of the watch for desktop notifications (`notify::transitions`)
    pub notify_seen: HashMap<String, notify::Seen>,
    /// GitHub as the node sees it, with its own token (`app/gh.rs`)
    pub gh: Gh,
}

impl App {
    /// The node a key names. Only the local node exists yet; a key of a node the window does
    /// not hold reads as a node that is down and empty.
    pub fn node(&self, id: &NodeId) -> &NodeView {
        static DOWN: std::sync::LazyLock<NodeView> = std::sync::LazyLock::new(NodeView::default);
        self.nodes.get(id).unwrap_or(&DOWN)
    }

    /// The node of this machine: the daemon the UI starts and restarts, and the one the
    /// header's daemon state is about.
    pub fn local(&self) -> &NodeView {
        self.node(&NodeId::local())
    }

    /// The local node, to set up a test.
    #[cfg(test)]
    pub fn local_node(&mut self) -> &mut NodeView {
        self.nodes.entry(NodeId::local()).or_default()
    }

    /// Reloads the cards of every node.
    fn load_homes(&mut self) -> Vec<Task<Msg>> {
        let mut tasks = Vec::new();
        for (id, n) in &mut self.nodes {
            let d = Daemon::for_node(id);
            n.stale = d.stale();
            let (id, sessions) = (id.clone(), n.sessions.clone());
            tasks.push(perform(
                move || termw::prof::timed("load_home", || data::load_home(&d, sessions)),
                move |h| Msg::Daemon(DaemonMsg::HomeLoaded(id, h)),
            ));
        }
        tasks
    }

    pub(crate) fn handle_daemon(&mut self, msg: DaemonMsg) -> Task<Msg> {
        match msg {
            DaemonMsg::Tick => {
                let mut tasks = self.load_homes();
                if let Some(p) = self.current_project() {
                    tasks.push(self.refresh(&p));
                }
                if let Some((p, _)) = &self.selected {
                    if Some(p) != self.current_project().as_ref() {
                        tasks.push(self.refresh(p));
                    }
                }
                Task::batch(tasks)
            }
            DaemonMsg::Sessions(node, list) => {
                // a node the window no longer holds: its watch is about to end
                let Some(n) = self.nodes.get_mut(&node) else {
                    return Task::none();
                };
                n.ok = list.is_some();
                n.sessions = list.unwrap_or_default();
                self.notify_transitions(&node);
                let Some(n) = self.nodes.get_mut(&node) else {
                    return Task::none();
                };
                let states = self.states.iter_mut().filter(|(k, _)| k.node == node);
                for st in states.map(|(_, st)| st).chain([&mut n.live]) {
                    st.set_sessions(&n.sessions);
                }
                Task::none()
            }
            DaemonMsg::HomeLoaded(node, h) => {
                if let Some(n) = self.nodes.get_mut(&node) {
                    n.ok = h.daemon_ok;
                    n.home = h;
                }
                Task::none()
            }
            // the UI starts and restarts the daemon of its own machine only
            DaemonMsg::Start => {
                let d = Daemon::local();
                perform(
                    move || {
                        d.connect_or_start()
                            .map(|_| "daemon started · sessions resume on start".to_string())
                    },
                    |r| Msg::Daemon(DaemonMsg::Ready(r.map_err(|e| format!("{e:#}")))),
                )
            }
            DaemonMsg::Restart => {
                self.push_event(
                    "restarting daemon… running sessions resume with the same id",
                    None,
                );
                let d = Daemon::local();
                perform(
                    move || {
                        d.restart()
                            .map(|_| "daemon updated · sessions resumed".to_string())
                    },
                    |r| Msg::Daemon(DaemonMsg::Ready(r.map_err(|e| format!("{e:#}")))),
                )
            }
            DaemonMsg::Ready(r) => {
                let ok = r.is_ok();
                match r {
                    Ok(m) => self.push_event(&m, None),
                    Err(e) => self.push_event(&format!("daemon: {e}"), None),
                }
                if let Some(n) = self.nodes.get_mut(&NodeId::local()) {
                    n.ok = ok;
                }
                let mut tasks = self.load_homes();
                // UI открывается там, где был: вкладки с панелями, затем экран
                if let Some(ui) = self.restore.take() {
                    tasks.extend(self.restore_ui(ui));
                }
                Task::batch(tasks)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_going_down_marks_only_itself() {
        let mut app = App::default();
        let other = NodeId::new("box");
        app.nodes.insert(other.clone(), NodeView::default());
        let _ = app.handle_daemon(DaemonMsg::Sessions(NodeId::local(), Some(Vec::new())));
        let _ = app.handle_daemon(DaemonMsg::Sessions(other.clone(), None));
        assert!(app.local().ok && !app.node(&other).ok);
        // a node the window does not hold reads as down and is not added
        let gone = NodeId::new("gone");
        let _ = app.handle_daemon(DaemonMsg::Sessions(gone.clone(), Some(Vec::new())));
        assert!(!app.node(&gone).ok && app.nodes.len() == 2);
    }
}
