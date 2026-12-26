//! Daemon state: what each node provides (`NodeView`), the periodic file tick, pushed session
//! list, daemon start/restart, index sync.

use super::Gh;
use crate::*;
use std::collections::BTreeMap;

/// Daemon messages, `Msg::Daemon`.
#[derive(Debug, Clone)]
pub enum DaemonMsg {
    /// the 2 s timer; reloads projects only from a daemon that does not push changes, and
    /// every `SAFETY_TICKS` ticks in a focused window (agent transcripts, branches)
    Tick,
    /// a node's daemon changed project data (`SessionsUpdate::projects_gen`)
    ProjectsChanged(NodeId, u64),
    /// revision counters pushed by a node's daemon watch (`WatchDelta` or legacy `projects_gen`)
    Revisions(NodeId, protoagent_protocol::WatchRevisions),
    /// session list pushed by a node's daemon watch; None — the daemon is unreachable
    Sessions(NodeId, Option<Vec<protoagent_protocol::SessionInfo>>),
    HomeLoaded(NodeId, HomeData),
    Start,
    Restart,
    Ready(Result<String, String>),
    /// the header's halt popover: open or closed
    HaltMenu(bool),
    /// halt all work (true) or resume it: on one node, or on every reachable node (`None`)
    Halt(Option<NodeId>, bool),
}

/// What one node's daemon provides. A node that fails greys out only what it serves: every
/// field here is that node's last answer. Its daemon is `Daemon::for_node` of its id.
#[derive(Default)]
pub struct NodeView {
    /// project cards and the daemon's health
    pub home: HomeData,
    /// the last session list from the node's watch
    pub sessions: std::sync::Arc<Vec<protoagent_protocol::SessionInfo>>,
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
    /// Linear issues as the node sees them, with each project's key (`app/gh.rs`)
    pub linear: super::gh::Linear,
    /// the last project generation the watch pushed; None — the daemon is down or too old to
    /// push it, so its projects are polled every tick
    pub projects_gen: Option<u64>,
    /// the last revision counters pushed by `watch_delta` (all `None` on legacy `watch`)
    pub revisions: protoagent_protocol::WatchRevisions,
    /// the colours this window kept locally went to the node's watch (`push_local_colors`)
    pub colors_pushed: bool,
}

/// Ticks (2 s each) between safety reloads of a daemon that pushes changes: 30 s.
pub const SAFETY_TICKS: u32 = 15;

/// An unfocused window runs one Tick in this many (every 10 s at the 2 s period).
pub const BG_TICKS: u32 = 5;

/// Returns true if any session referenced by `st` differs between `st.daemon_status` and
/// `new_sessions` (comparing via `st.info_of` so direct test mutations are also respected).
fn project_sessions_differ(
    st: &ProjectState,
    new_sessions: &std::sync::Arc<Vec<protoagent_protocol::SessionInfo>>,
    new_index: &HashMap<String, usize>,
) -> bool {
    if std::sync::Arc::ptr_eq(&st.daemon_status, new_sessions) {
        return false;
    }
    let differs = |id: &str| st.info_of(id) != new_index.get(id).and_then(|&i| new_sessions.get(i));
    if st.assignments.iter().any(|a| differs(&a.id)) {
        return true;
    }
    if st.peaks.keys().any(|id| differs(id)) {
        return true;
    }
    st.runs.iter().any(|run| {
        (0..run.steps.len())
            .any(|i| protoagent_ui_lib::pipeline_view::step_session(run, i).is_some_and(differs))
    })
}

impl App {
    /// Colours picked before the node kept them (local entries from `ui.json`, remote entries
    /// kept in memory for this window): once per watch, the ones the node lacks go to it.
    fn push_local_colors(&mut self, node: &NodeId) -> Task<Msg> {
        let Some(n) = self.nodes.get_mut(node) else {
            return Task::none();
        };
        if n.colors_pushed || !n.ok {
            return Task::none();
        }
        n.colors_pushed = true;
        let tasks = (n.sessions.iter())
            .filter_map(|i| {
                let key = SessionKey {
                    node: node.clone(),
                    id: i.name.clone(),
                };
                let c = *self.rail.tab_colors.get(&key)?;
                (i.color != Some(c)).then_some((key, c))
            })
            .map(|(key, c)| super::sessions::send_color(key, Some(c)));
        Task::batch(tasks.collect::<Vec<_>>())
    }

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

    /// Every reachable node has all work halted (`Request::Halt`).
    pub fn halted(&self) -> bool {
        let up = self.nodes.values().filter(|n| n.ok).count();
        up > 0 && self.halted_nodes().len() == up
    }

    /// The reachable nodes with all work halted.
    pub fn halted_nodes(&self) -> Vec<NodeId> {
        (self.nodes.keys())
            .filter(|id| self.node_halted(id))
            .cloned()
            .collect()
    }

    /// This node is reachable and has all work halted.
    pub fn node_halted(&self, id: &NodeId) -> bool {
        (self.nodes.get(id))
            .is_some_and(|n| n.ok && n.home.health.as_ref().is_some_and(|h| h.halted))
    }

    /// Reloads the cards of every node, or of `only`.
    fn load_homes(&mut self, only: Option<&NodeId>) -> Vec<Task<Msg>> {
        let mut tasks = Vec::new();
        for (id, n) in &mut self.nodes {
            if only.is_some_and(|o| o != id) {
                continue;
            }
            let d = Daemon::for_node(id);
            let (id, sessions) = (id.clone(), n.sessions.clone());
            tasks.push(perform(
                move || termw::prof::timed("load_home", || data::load_home(&d, &sessions)),
                move |h| Msg::Daemon(DaemonMsg::HomeLoaded(id, h)),
            ));
        }
        tasks
    }

    /// Returns the reachable nodes whose projects should reload on this tick: nodes lacking
    /// `projects_gen` (older daemons) reload every tick; local and legacy remote daemons run
    /// the periodic safety tick while focused; delta-capable remote daemons skip idle safety
    /// reloads because they push `projects_gen` and `health_rev`.
    pub(crate) fn reload_due_nodes(&mut self) -> Vec<NodeId> {
        self.ticks = self.ticks.wrapping_add(1);
        let safety = self.window_focused && self.ticks.is_multiple_of(SAFETY_TICKS);
        self.nodes
            .iter()
            .filter(|(id, n)| {
                n.ok && (n.projects_gen.is_none()
                    || (safety && (id.is_local() || n.revisions.health_rev.is_none())))
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The projects a reload reads: the current one and the one of the selected session.
    pub(crate) fn open_projects(&self) -> Vec<ProjectKey> {
        let mut v: Vec<ProjectKey> = self.current_project().into_iter().collect();
        if let Some((p, _)) = &self.selected {
            if !v.contains(p) {
                v.push(p.clone());
            }
        }
        v
    }

    /// Reloads the cards and the open projects of every node, or of `only`.
    fn reload(&mut self, only: Option<&NodeId>) -> Task<Msg> {
        let mut tasks = self.load_homes(only);
        let on = |p: &ProjectKey| only.is_none_or(|o| *o == p.node);
        let open = self.open_projects();
        tasks.extend(open.iter().filter(|p| on(p)).map(|p| self.refresh(p)));
        Task::batch(tasks)
    }

    pub(crate) fn handle_daemon(&mut self, msg: DaemonMsg) -> Task<Msg> {
        match msg {
            DaemonMsg::Tick => {
                if self.palette.open {
                    let items = self.palette_items();
                    self.palette.update_items(&items);
                }
                let mut tasks = Vec::new();
                for node in self.reload_due_nodes() {
                    tasks.push(self.reload(Some(&node)));
                }
                // Live auto-reload check while the Files workspace tab is visible on screen (in
                // Win::Main on Screen::Terminal or in any auxiliary OS window).
                if self.files_shown() {
                    tasks.push(self.tick_git_status());
                    if self.files.editor.has_tabs() {
                        tasks.push(self.check_active_tab_external());
                    }
                }
                Task::batch(tasks)
            }
            DaemonMsg::ProjectsChanged(node, gen) => match self.nodes.get_mut(&node) {
                Some(n) if n.projects_gen != Some(gen) => {
                    n.projects_gen = Some(gen);
                    n.revisions.projects_gen = Some(gen);
                    self.reload(Some(&node))
                }
                _ => Task::none(),
            },
            DaemonMsg::Revisions(node, rev) => {
                let (reload_home, poll_gh, poll_linear) = match self.nodes.get_mut(&node) {
                    Some(n) => {
                        let prev = n.revisions;
                        let reload = (rev.projects_gen.is_some()
                            && n.projects_gen != rev.projects_gen)
                            || (rev.health_rev.is_some() && prev.health_rev != rev.health_rev);
                        let gh = rev.github_rev.is_some() && prev.github_rev != rev.github_rev;
                        let linear = rev.linear_rev.is_some() && prev.linear_rev != rev.linear_rev;
                        n.revisions = rev;
                        if rev.projects_gen.is_some() {
                            n.projects_gen = rev.projects_gen;
                        }
                        (reload, gh, linear)
                    }
                    None => return Task::none(),
                };
                let mut tasks = Vec::new();
                if reload_home {
                    tasks.push(self.reload(Some(&node)));
                }
                if poll_gh {
                    tasks.push(self.gh_poll_node(&node));
                }
                if poll_linear {
                    tasks.push(self.linear_poll_node(&node));
                }
                Task::batch(tasks)
            }
            DaemonMsg::Sessions(node, list) => {
                // a node the window no longer holds: its watch is about to end
                let Some(n) = self.nodes.get_mut(&node) else {
                    return Task::none();
                };
                n.ok = list.is_some();
                if list.is_none() {
                    n.projects_gen = None; // the next watch counts from its own start
                    n.revisions = Default::default();
                    n.colors_pushed = false; // a restarted daemon may be a newer one
                    n.gh.reset_poll_state();
                    n.linear.reset_poll_state();
                    if let Some(r) = self.fl.fleet.get_mut(&node) {
                        r.last_machine_rev = None;
                    }
                }
                let sessions_changed = match &list {
                    Some(l) => n.sessions.as_slice() != l.as_slice(),
                    None => node.is_local() && !n.sessions.is_empty(),
                };
                if sessions_changed {
                    if let Some(l) = &list {
                        for id in crate::termworker::newly_running(&n.sessions, l) {
                            let key = SessionKey {
                                node: node.clone(),
                                id,
                            };
                            crate::term_cmd(&key, crate::TermCmd::Recheck);
                        }
                    }
                }
                // a node away keeps its last known sessions (FLEET-DESIGN decision 4); the
                // local daemon down has none
                match list {
                    Some(l) if sessions_changed => n.sessions = std::sync::Arc::new(l),
                    Some(_) => {}
                    None if node.is_local() => {
                        if sessions_changed {
                            n.sessions = Default::default();
                        }
                    }
                    None => return Task::none(),
                }
                if sessions_changed {
                    self.notify_transitions(&node);
                }
                let Some(n) = self.nodes.get_mut(&node) else {
                    return Task::none();
                };
                let index = if !sessions_changed
                    && std::sync::Arc::ptr_eq(&n.live.daemon_status, &n.sessions)
                    && n.live.session_index_len == n.sessions.len()
                {
                    std::sync::Arc::clone(&n.live.session_index)
                } else {
                    let idx = crate::data::index_sessions(&n.sessions);
                    n.live.set_sessions_with_index(&n.sessions, &idx);
                    idx
                };
                for (_, st) in self.states.iter_mut().filter(|(k, _)| k.node == node) {
                    if project_sessions_differ(st, &n.sessions, &index) {
                        st.set_sessions_with_index(&n.sessions, &index);
                    }
                }
                if !self.rail.tab_colors.is_empty() {
                    let live = &n.live;
                    self.rail.tab_colors.retain(|k, c| {
                        k.node != node || live.info_of(&k.id).and_then(|i| i.color) != Some(*c)
                    });
                }
                if !self.rail.tab_colors_cleared.is_empty() {
                    let live = &n.live;
                    self.rail.tab_colors_cleared.retain(|k, ready| {
                        k.node != node
                            || !*ready
                            || live.info_of(&k.id).is_some_and(|i| i.color.is_some())
                    });
                }
                self.push_local_colors(&node)
            }
            DaemonMsg::HomeLoaded(node, h) => {
                let daemon_ok = h.daemon_ok;
                if let Some(n) = self.nodes.get_mut(&node) {
                    n.ok = h.daemon_ok;
                    n.stale = h.stale;
                    // a node away keeps its last known projects in the rail, dimmed
                    if h.daemon_ok || node.is_local() {
                        n.home = h;
                    }
                }
                self.sync_feed_views();
                if daemon_ok
                    && !self.launch.catalogs.contains_key(&node)
                    && self.launch.catalog_pending.insert(node.clone())
                {
                    return self.fetch_agent_catalog(node, None, false);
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
            DaemonMsg::HaltMenu(open) => {
                self.halt_menu = open;
                Task::none()
            }
            DaemonMsg::Halt(only, on) => {
                self.halt_menu = false;
                let nodes: Vec<NodeId> = (self.nodes.iter())
                    .filter(|(id, n)| n.ok && only.as_ref().is_none_or(|o| o == *id))
                    .map(|(id, _)| id.clone())
                    .collect();
                // the daemons bump their project generation: the watch reloads `Health`
                perform(
                    move || {
                        // every node gets it: one old or unreachable daemon does not spare the rest
                        let failed: Vec<String> = (nodes.iter())
                            .filter_map(|id| {
                                let d = Daemon::for_node(id);
                                let r = d.with_conn(|c| c.call_halt(on));
                                r.err().map(|e| format!("node {id}: {e:#}"))
                            })
                            .collect();
                        if !failed.is_empty() {
                            anyhow::bail!("{}", failed.join("; "));
                        }
                        let what = match on {
                            true => "all sessions stopped · nothing starts until you resume",
                            false => "work resumed · sessions can start again",
                        };
                        Ok(match &only {
                            Some(id) => format!("{}: {what}", id.as_str()),
                            None => what.to_string(),
                        })
                    },
                    |r| done(r, None),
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
                let mut tasks = self.load_homes(None);
                // UI opens where it left off: tabs with panes, then the screen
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
    fn local_colours_go_to_the_node_once_per_watch() {
        let mut app = App::default();
        app.rail.tab_colors.insert(SessionKey::local("a"), 2);
        app.rail.tab_colors.insert(SessionKey::local("b"), 3);
        let info = |name: &str, color| protoagent_protocol::SessionInfo {
            name: name.into(),
            color,
            ..Default::default()
        };
        // "b" the node has already; "c" has no local colour
        let list = vec![info("a", None), info("b", Some(3)), info("c", None)];
        let local = NodeId::local();
        let first = app.handle_daemon(DaemonMsg::Sessions(local.clone(), Some(list.clone())));
        assert_eq!(first.units(), 1, "only the colour the node lacks");
        // "b" was confirmed by the daemon watch and dropped from the local overlay
        assert_eq!(
            app.rail.tab_colors.get(&SessionKey::local("b")),
            None,
            "confirmed colour dropped"
        );
        let again = app.handle_daemon(DaemonMsg::Sessions(local.clone(), Some(list.clone())));
        assert_eq!(again.units(), 0, "once per watch");
        let _ = app.handle_daemon(DaemonMsg::Sessions(local.clone(), None));
        let back = app.handle_daemon(DaemonMsg::Sessions(local, Some(list)));
        assert_eq!(back.units(), 1, "a new watch sends again");

        // A local colour must never push to a remote node sharing the same session id.
        let remote = NodeId::new("box");
        app.nodes.insert(remote.clone(), NodeView::default());
        let remote_push =
            app.handle_daemon(DaemonMsg::Sessions(remote, Some(vec![info("a", None)])));
        assert_eq!(
            remote_push.units(),
            0,
            "local colour does not leak to remote node"
        );
    }

    #[test]
    fn a_node_going_down_marks_only_itself() {
        let mut app = App::default();
        let other = NodeId::new("box");
        app.nodes.insert(other.clone(), NodeView::default());
        let _ = app.handle_daemon(DaemonMsg::Sessions(NodeId::local(), Some(Vec::new())));
        let s = protoagent_protocol::SessionInfo {
            name: "s1".into(),
            ..Default::default()
        };
        let _ = app.handle_daemon(DaemonMsg::Sessions(other.clone(), Some(vec![s])));
        let _ = app.handle_daemon(DaemonMsg::Sessions(other.clone(), None));
        assert!(app.local().ok && !app.node(&other).ok);
        // a node away keeps its last known sessions; the local daemon down has none
        assert_eq!(app.node(&other).sessions.len(), 1);
        // a node the window does not hold reads as down and is not added
        let gone = NodeId::new("gone");
        let _ = app.handle_daemon(DaemonMsg::Sessions(gone.clone(), Some(Vec::new())));
        assert!(!app.node(&gone).ok && app.nodes.len() == 2);
    }

    #[test]
    fn home_loaded_carries_the_stale_daemon_flag() {
        let mut app = App::default();
        let home = |stale| crate::data::HomeData {
            daemon_ok: true,
            stale,
            ..Default::default()
        };
        let _ = app.handle_daemon(DaemonMsg::HomeLoaded(NodeId::local(), home(true)));
        assert!(app.local().stale);
        let _ = app.handle_daemon(DaemonMsg::HomeLoaded(NodeId::local(), home(false)));
        assert!(!app.local().stale);
    }

    #[test]
    fn projects_reload_on_push_and_slowly_otherwise() {
        let mut app = App::default();
        let local = NodeId::local();
        // an old daemon (up, no generation): every tick reloads, as before
        let _ = app.handle_daemon(DaemonMsg::Sessions(local.clone(), Some(Vec::new())));
        assert_eq!(app.reload_due_nodes(), vec![local.clone()]);
        assert_eq!(app.reload_due_nodes(), vec![local.clone()]);
        let _ = app.handle_daemon(DaemonMsg::ProjectsChanged(local.clone(), 7));
        assert_eq!(app.local().projects_gen, Some(7));
        // a pushing daemon: only the safety reload, every SAFETY_TICKS ticks, focused only
        app.ticks = 0;
        let due = (0..SAFETY_TICKS * 2)
            .filter(|_| app.reload_due_nodes().contains(&local))
            .count();
        assert_eq!(due, 2);
        app.window_focused = false;
        assert!(!(0..SAFETY_TICKS * 2).any(|_| !app.reload_due_nodes().is_empty()));
        // a node that is down is not polled: nothing to load until its watch is back (#373)
        let other = NodeId::new("box");
        app.nodes.insert(other.clone(), NodeView::default());
        let _ = app.handle_daemon(DaemonMsg::Sessions(other.clone(), None));
        assert!(!(0..SAFETY_TICKS * 2).any(|_| !app.reload_due_nodes().is_empty()));
        // back up with an old daemon: only `box` reloads, not pushing `local`
        let _ = app.handle_daemon(DaemonMsg::Sessions(other.clone(), Some(Vec::new())));
        assert_eq!(app.reload_due_nodes(), vec![other]);
    }

    #[test]
    fn an_action_on_a_pushing_node_leaves_the_refresh_to_the_push() {
        let mut app = App::default();
        let p = ProjectKey {
            node: NodeId::local(),
            path: "/w".into(),
        };
        app.screen = Screen::Project(p.clone());
        // an old daemon (no generation) does not push: the action refreshes itself
        let _ = app.handle_daemon(DaemonMsg::Sessions(NodeId::local(), Some(Vec::new())));
        assert_eq!(app.refresh_unpushed(&p).units(), 1);
        let _ = app.handle_daemon(DaemonMsg::ProjectsChanged(NodeId::local(), 1));
        assert_eq!(app.refresh_unpushed(&p).units(), 0);
        // the push reloads only open projects
        app.screen = Screen::Home;
        assert_eq!(app.refresh_unpushed(&p).units(), 1);
    }

    #[test]
    fn unchanged_project_skips_redundant_session_update() {
        let mut app = App::default();
        let local = NodeId::local();
        let info = |name: &str, peak_kb| protoagent_protocol::SessionInfo {
            name: name.into(),
            peak_kb,
            ..Default::default()
        };
        let assign = |id: &str| protoagent_core::store::Assignment {
            id: id.into(),
            ..Default::default()
        };
        let key_a = ProjectKey::local("/a");
        let key_b = ProjectKey::local("/b");
        let key_c = ProjectKey::local("/c");
        app.states.insert(
            key_a.clone(),
            ProjectState {
                node: local.clone(),
                path: "/a".into(),
                assignments: vec![assign("s-a")],
                ..Default::default()
            },
        );
        app.states.insert(
            key_b.clone(),
            ProjectState {
                node: local.clone(),
                path: "/b".into(),
                assignments: vec![assign("s-b")],
                ..Default::default()
            },
        );
        let run: protoagent_core::pipeline::Run = serde_json::from_str(
            r#"{
              "v": 1, "id": "r1",
              "pipeline": {"name": "check", "step": [{"id": "test", "run": "cargo test"}]},
              "roles": [], "workdir": "/c", "state": "running", "cursor": 0,
              "steps": [{"attempt": 0, "state": "running", "assignment": "s-c", "since": "2026-12-26T00:00:00Z"}],
              "history": [], "created_at": "2026-12-26T00:00:00Z"
            }"#,
        )
        .expect("valid run fixture");
        app.states.insert(
            key_c.clone(),
            ProjectState {
                node: local.clone(),
                path: "/c".into(),
                runs: vec![run],
                ..Default::default()
            },
        );

        let list1 = vec![info("s-a", 10), info("s-b", 20), info("s-c", 30)];
        let _ = app.handle_daemon(DaemonMsg::Sessions(local.clone(), Some(list1.clone())));
        let arc_v1 = std::sync::Arc::clone(&app.local().sessions);
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_a].daemon_status,
            &arc_v1
        ));
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_b].daemon_status,
            &arc_v1
        ));
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_c].daemon_status,
            &arc_v1
        ));

        // Identical snapshot: keeps existing Arc on node and every project.
        let _ = app.handle_daemon(DaemonMsg::Sessions(local.clone(), Some(list1)));
        assert!(std::sync::Arc::ptr_eq(&app.local().sessions, &arc_v1));

        // Only project A's session changes: B and C keep pointing at arc_v1.
        let list2 = vec![info("s-a", 15), info("s-b", 20), info("s-c", 30)];
        let _ = app.handle_daemon(DaemonMsg::Sessions(local.clone(), Some(list2)));
        let arc_v2 = std::sync::Arc::clone(&app.local().sessions);
        assert!(!std::sync::Arc::ptr_eq(&arc_v1, &arc_v2));
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_a].daemon_status,
            &arc_v2
        ));
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_b].daemon_status,
            &arc_v1
        ));
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_c].daemon_status,
            &arc_v1
        ));
        assert_eq!(app.states[&key_a].peaks.get("s-a"), Some(&15));

        // Only project C's pipeline step session changes: C updates, B still stays on arc_v1.
        let list3 = vec![info("s-a", 15), info("s-b", 20), info("s-c", 99)];
        let _ = app.handle_daemon(DaemonMsg::Sessions(local, Some(list3)));
        let arc_v3 = std::sync::Arc::clone(&app.local().sessions);
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_c].daemon_status,
            &arc_v3
        ));
        assert!(std::sync::Arc::ptr_eq(
            &app.states[&key_b].daemon_status,
            &arc_v1
        ));
    }
}
