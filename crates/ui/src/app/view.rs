//! View state: inspector tabs, launch options, the row menu, the project tab, window focus
//! and modifiers.

use crate::*;

/// Where a session menu is open: one session is in the rail, a table and a pane at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAt {
    Row,
    Rail,
    Head,
}

/// Inspector pane state: active tab, artifact filter, expanded PR groups, and error tail.
#[derive(Debug, Default)]
pub struct InspectorUi {
    pub tab: InspectorTab,
    pub art_filter: Option<String>,
    /// inspector PR groups shown in full
    pub open: Vec<protoagent_ui_lib::model::PrState>,
    /// screen tail of the inspected errored session: (run key, lines)
    pub tail: (String, Vec<(String, bool)>),
    /// reads of `tail`'s key so far (an empty answer is retried a few times)
    pub tail_tries: u8,
}

/// View state messages, `Msg::View`.
#[derive(Debug, Clone)]
pub enum ViewMsg {
    ModifiersChanged(keyboard::Modifiers),
    WindowFocused(bool),
    SetAgent(String),
    OpenLaunch,
    SetLaunch(persist::LaunchOpts),
    InspectorTab(InspectorTab),
    /// artifact kind filter in the inspector; None = all
    ArtFilter(Option<String>),
    /// inspector PR group: show all its PRs / only the first three
    InspectorExpand(protoagent_ui_lib::model::PrState),
    /// screen tail of an errored session for the inspector: (run key, lines)
    InspectorTail(String, Vec<(String, bool)>),
    /// the session's Activity turns from its daemon; None: nothing to show
    Activity(SessionKey, Option<crate::ActivityFeed>),
    /// select a session and open its limits (inspector Resources tab)
    ShowLimits {
        project: ProjectKey,
        session: SessionKey,
    },
    /// open (Some) / close a session's menu: `⋯` of a table row or the pane header,
    /// right click in the rail
    RowMenu(Option<(SessionKey, MenuAt)>),
    ProjectTab(ProjectTab),
    SessionFilter(SessionFilter),
    /// open the screen of a pipeline run: (project, run id)
    OpenRun(ProjectKey, String),
    /// node-local per-agent catalogs loaded from `node`'s daemon (`None` on transport error)
    AgentCatalogLoaded {
        node: NodeId,
        catalogs: Option<Vec<protoagent_protocol::AgentCatalog>>,
    },
}

impl App {
    /// Fetches per-agent model and custom-agent catalogs from `node`'s daemon asynchronously.
    ///
    /// Falls back to local backend discovery only when `node` is local and the local daemon
    /// predates `cap::AGENT_CATALOG`; remote nodes never show the UI host's local catalogs.
    pub(in crate::app) fn fetch_agent_catalog(
        &self,
        node: NodeId,
        workdir: Option<String>,
        refresh: bool,
    ) -> Task<Msg> {
        let d = Daemon::for_node(&node);
        let msg_node = node.clone();
        perform(
            move || match d.with_conn(|c| c.agent_catalog(workdir.as_deref(), refresh)) {
                Ok(Some(list)) => Some(list),
                Ok(None) => {
                    if node.is_local() {
                        let home = protoagent_core::paths::home();
                        for backend in protoagent_core::backend::all_backends() {
                            if refresh || backend.catalog_stale(&home) {
                                let _ = backend.refresh_catalog(&home);
                            }
                        }
                        let wd = workdir.as_deref().map(std::path::Path::new);
                        Some(protoagent_core::backend::agent_catalogs(&home, wd))
                    } else {
                        Some(Vec::new())
                    }
                }
                Err(_) => None,
            },
            move |catalogs| {
                Msg::View(ViewMsg::AgentCatalogLoaded {
                    node: msg_node,
                    catalogs,
                })
            },
        )
    }

    pub(crate) fn handle_view(&mut self, msg: ViewMsg) -> Task<Msg> {
        match msg {
            ViewMsg::ModifiersChanged(m) => {
                self.keys.digit_mods_held = self.keys.map.digit_mods() == Some(m);
                self.keys.shift_held = m.shift();
                self.keys.cmd_held = m.command() || m.control();
                self.keys.ctrl_held = m.control();
                self.keys.alt_held = m.alt();
                let zoom_held = m.contains(self.keys.map.mouse_mods());
                if !zoom_held {
                    self.keys.zoom_wheel_accum.reset();
                    self.keys.zoom_wheel_win = None;
                }
                self.keys.zoom_mod_held = zoom_held;
                Task::none()
            }
            ViewMsg::WindowFocused(on) => {
                self.window_focused = on;
                // a chord half typed elsewhere is not this window's
                if !on {
                    self.keys.rebinding = None;
                    self.keys.zoom_wheel_accum.reset();
                    self.keys.zoom_wheel_win = None;
                    self.files.drag = super::files::FileDrag::Idle;
                    self.tab_drag.stop_edge_scroll();
                }
                // another window on the same daemon may have resized these PTYs to its panes;
                // the focused window sends its sizes again, or its grid and the PTY disagree
                if on {
                    for (key, t) in &self.ws.terms {
                        let mut s = t.shared.lock().unwrap();
                        if !s.focused {
                            continue;
                        }
                        if s.pending_ping_pong && s.reclaim().is_none() {
                            // Let `flush_pending_ping_pong` run the redraw without a redundant
                            // same-size `pending_pty` racing its 120 ms sleep.
                            continue;
                        }
                        if s.reclaim().is_some() {
                            // Restoring our size already delivers SIGWINCH.
                            s.pending_ping_pong = false;
                        }
                        s.pending_pty = Some(s.want());
                        drop(s);
                        crate::term_cmd(key, crate::TermCmd::Wake);
                    }
                    return self.check_active_tab_external();
                }
                // layout changes come from the user, i.e. while focused; unfocused the Tick
                // slows to 30 s, so a crash or logout then would lose them without this
                if !on {
                    return self.save_ui();
                }
                Task::none()
            }

            ViewMsg::SetAgent(a) => {
                self.launch.set_agent(a);
                Task::none()
            }
            ViewMsg::OpenLaunch => {
                self.rail.quick_launch = None;
                let (node, wd) = match self.current_project() {
                    Some(p) => (p.node, Some(p.path)),
                    None => (NodeId::local(), None),
                };
                self.modal = Some(modal::Kind::Launch {
                    agent: self.launch.agent.clone(),
                });
                self.fetch_agent_catalog(node, wd, false)
            }
            ViewMsg::SetLaunch(mut o) => {
                o.sanitize_for_agent(&self.launch.agent);
                self.launch.opts = o;
                Task::none()
            }
            ViewMsg::InspectorTab(t) => {
                self.insp.tab = t;
                // the tab fills now, not on the next tick
                self.activity_poll()
            }
            ViewMsg::ArtFilter(k) => {
                self.insp.art_filter = k;
                Task::none()
            }
            ViewMsg::ShowLimits { project, session } => {
                self.selected = Some((project, session));
                self.layout.inspector_open = true;
                self.insp.tab = InspectorTab::Resources;
                Task::none()
            }
            ViewMsg::InspectorExpand(k) => {
                match self.insp.open.iter().position(|x| *x == k) {
                    Some(i) => {
                        self.insp.open.remove(i);
                    }
                    None => self.insp.open.push(k),
                }
                Task::none()
            }
            ViewMsg::InspectorTail(key, lines) => {
                if self.insp.tail.0 == key {
                    self.insp.tail.1 = lines;
                }
                Task::none()
            }
            ViewMsg::Activity(session, feed) => {
                const ACTIVITY_MAX: usize = 32;
                self.activity_lru.retain(|k| *k != session);
                match feed {
                    Some(f) => {
                        self.activity_lru.push_back(session.clone());
                        self.activity.insert(session, f);
                        let mut i = 0;
                        while self.activity.len() > ACTIVITY_MAX && i < self.activity_lru.len() {
                            let cand = &self.activity_lru[i];
                            let pinned = self.selected.as_ref().is_some_and(|(_, s)| s == cand)
                                || self.ws.focused_key() == Some(cand);
                            if pinned {
                                i += 1;
                                continue;
                            }
                            if let Some(old) = self.activity_lru.remove(i) {
                                self.activity.remove(&old);
                            }
                        }
                    }
                    None => {
                        self.activity.remove(&session);
                    }
                };
                Task::none()
            }
            ViewMsg::RowMenu(id) => {
                self.rail.row_menu = id;
                Task::none()
            }
            ViewMsg::ProjectTab(t) => {
                if let Some(pk) = self.active_project_key() {
                    self.set_project_tab(pk.clone(), t);
                    self.runs.open_runs.remove(&pk);
                }
                Task::none()
            }
            ViewMsg::SessionFilter(f) => {
                self.session_filter = f;
                Task::none()
            }
            ViewMsg::OpenRun(project, run) => {
                let key = SessionKey::project(&project);
                self.open_tool_tab(&project, &key);
                self.set_project_tab(project.clone(), ProjectTab::Pipelines);
                self.runs.open_runs.insert(project, run);
                self.runs.sel = None;
                self.runs.over_tab = crate::app::OverTab::Summary;
                self.runs.doc_open = None;
                self.runs.doc_body = None;
                self.runs.new_run_open = false;
                self.run_tail_poll()
            }
            ViewMsg::AgentCatalogLoaded { node, catalogs } => {
                if let Some(list) = catalogs {
                    self.launch.apply_catalogs(node, list);
                } else {
                    self.launch.catalog_pending.remove(&node);
                }
                Task::none()
            }
        }
    }
}
