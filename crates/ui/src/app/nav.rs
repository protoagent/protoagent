//! Navigation: home, projects (open, load, init, pick a folder).

use crate::*;

/// Navigation messages, `Msg::Nav`.
// a message lives for one update: the size of a variant does not matter
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum NavMsg {
    Home,
    General,
    OpenProject(ProjectKey),
    ProjectLoaded(ProjectState, bool),
    ProjectError(String),
    PickFolder,
    FolderPicked(Result<String, String>),
    InitProject {
        project: ProjectKey,
        name: String,
        desc: String,
    },
    /// Remove… on a project row: confirm first
    ForgetOpen(ProjectKey, String),
    /// drop the project from its node's recents
    Forget(ProjectKey),
}

#[cfg(test)]
pub(crate) const STATES_MAX: usize = 32;
#[cfg(not(test))]
const STATES_MAX: usize = 32;

impl App {
    pub(crate) fn handle_nav(&mut self, msg: NavMsg) -> Task<Msg> {
        match msg {
            NavMsg::Home => {
                self.screen = Screen::Home;
                Task::none()
            }
            NavMsg::ForgetOpen(project, name) => {
                self.fl.dialog = None;
                self.modal = Some(modal::Kind::Forget { project, name });
                Task::none()
            }
            NavMsg::Forget(project) => {
                self.modal = None;
                // the inspector would keep showing a session of a project no longer listed
                if self.selected.as_ref().is_some_and(|(p, _)| *p == project) {
                    self.selected = None;
                }
                let cfg_key = SessionKey::config(&project);
                let proj_key = SessionKey::project(&project);
                let run_keys: Vec<SessionKey> = self
                    .ws
                    .areas
                    .values()
                    .flat_map(|g| g.grid.iter())
                    .flat_map(|(_, grp)| grp.tabs.iter())
                    .filter(|k| k.run_key().is_some_and(|(p, _)| p == project))
                    .cloned()
                    .collect();
                if self
                    .files
                    .editor
                    .return_to
                    .as_ref()
                    .is_some_and(|r| match &r.dest {
                        app::ReturnDest::Screen(
                            Screen::Project(p) | Screen::Prs(p, _) | Screen::Run(p, _),
                        ) => *p == project,
                        app::ReturnDest::WorkspaceTab(k) => {
                            *k == cfg_key || *k == proj_key || run_keys.contains(k)
                        }
                        app::ReturnDest::Screen(_) => false,
                    })
                {
                    self.files.editor.return_to = None;
                }
                self.configs.remove(&project);
                let mut closed_any = false;
                for k in std::iter::once(cfg_key)
                    .chain(std::iter::once(proj_key))
                    .chain(run_keys)
                {
                    if self.ws.locate(&k).is_some() {
                        self.ws.close_session(&k);
                        closed_any = true;
                    }
                }
                if closed_any {
                    let _ = self.after_close();
                }
                self.states_lru.retain(|k| *k != project);
                if let Some(removed) = self.states.remove(&project) {
                    for a in removed.assignments {
                        let sk = project.session(&a.id);
                        self.activity.remove(&sk);
                        self.activity_lru.retain(|k| *k != sk);
                    }
                }
                let d = Daemon::for_node(&project.node);
                perform(
                    move || {
                        match d.with_conn(|c| c.project_forget(&project.path)) {
                            Ok(()) => Ok(format!("removed {} from the projects", project.path)),
                            // no older request does it: the node needs a newer daemon
                            Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                anyhow::bail!("this daemon cannot remove projects yet: restart it")
                            }
                            Err(e) => Err(e),
                        }
                    },
                    |r| done(r, None),
                )
            }
            NavMsg::General => Task::done(Msg::Nav(NavMsg::OpenProject(ProjectKey::local(
                data::general_path(),
            )))),
            NavMsg::OpenProject(project) => {
                // a node's folders are not readable here: its daemon validates the path
                let local = project.node.is_local();
                if local && !project_exists(&project.path) && project.path != data::general_path() {
                    self.fields = modal::Fields {
                        name: std::path::Path::new(&project.path)
                            .file_name()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default(),
                        desc: String::new(),
                        ..Default::default()
                    };
                    self.modal = Some(modal::Kind::Init { project });
                    return modal_focus();
                }
                let d = Daemon::for_node(&project.node);
                let summarize = self.prefs.summaries;
                perform(
                    move || data::open_project(&d, &project.path, summarize),
                    |r| match r {
                        Ok(s) => Msg::Nav(NavMsg::ProjectLoaded(s, true)),
                        Err(e) => Msg::Nav(NavMsg::ProjectError(format!("{e:#}"))),
                    },
                )
            }
            NavMsg::ProjectLoaded(mut state, navigate) => {
                let key = state.key();
                if let Some(ord) = self.rail.order.get(&key).filter(|o| !o.is_empty()) {
                    // new items (not in the list) go on top as before; the rest keep manual order
                    let mut rank: HashMap<&str, usize> = HashMap::with_capacity(ord.len());
                    for (i, id) in ord.iter().enumerate() {
                        rank.entry(id.as_str()).or_insert(i + 1);
                    }
                    state
                        .assignments
                        .sort_by_key(|a| rank.get(a.id.as_str()).copied().unwrap_or(0));
                }
                state.set_sessions(&self.node(&key.node).sessions);
                if !key.node.is_local() {
                    if let Some(prev) = self.states.get(&key) {
                        for (id, files) in &prev.run_files {
                            if !files.summary.is_empty() {
                                state.run_files.entry(id.clone()).or_default().summary =
                                    files.summary.clone();
                            }
                        }
                    }
                }
                self.runs.retro_generating.retain(|run_id, sid| {
                    if !state.runs.iter().any(|r| r.id == *run_id) {
                        return true;
                    }
                    let Some(sid) = sid.as_deref() else {
                        return true;
                    };
                    match state.daemon_status.iter().find(|s| s.id == sid) {
                        Some(s) => matches!(
                            s.status,
                            protoagent_protocol::Status::Running
                                | protoagent_protocol::Status::Restarting
                        ),
                        None => !state.assignments.iter().any(|a| a.id == sid),
                    }
                });
                self.states_lru.retain(|k| *k != key);
                self.states_lru.push_back(key.clone());
                self.states.insert(key.clone(), state);
                if self.states.len() > STATES_MAX {
                    let open = self.open_projects();
                    let mut i = 0;
                    while self.states.len() > STATES_MAX && i < self.states_lru.len() {
                        let candidate = &self.states_lru[i];
                        let pinned = open.contains(candidate)
                            || self.ws.terms.values().any(|t| t.project == *candidate)
                            || self.ws.locate(&SessionKey::config(candidate)).is_some()
                            || self.ws.locate(&SessionKey::project(candidate)).is_some()
                            || self.ws.areas.values().any(|g| {
                                g.grid.iter().any(|(_, grp)| {
                                    grp.tabs
                                        .iter()
                                        .any(|k| k.run_key().is_some_and(|(p, _)| &p == candidate))
                                })
                            });
                        if pinned {
                            i += 1;
                            continue;
                        }
                        if let Some(old) = self.states_lru.remove(i) {
                            self.states.remove(&old);
                        }
                    }
                }
                self.sync_feed_views();
                // a legacy run screen of this project opened while it loaded stays open
                if navigate && !matches!(&self.screen, Screen::Run(k, _) if *k == key) {
                    let proj_tab = SessionKey::project(&key);
                    self.open_tool_tab(&key, &proj_tab);
                    self.selected = None;
                }
                let pending: Vec<SessionKey> = self
                    .ws
                    .terms
                    .iter()
                    .filter(|(_, t)| !t.init_requested)
                    .map(|(k, _)| k.clone())
                    .collect();
                let tasks: Vec<Task<Msg>> =
                    pending.iter().map(|s| self.maybe_init_feed(s)).collect();
                Task::batch(tasks)
            }
            NavMsg::ProjectError(e) => {
                self.push_event(&e, None);
                Task::none()
            }
            NavMsg::PickFolder => {
                let start = self.default_project_parent();
                Task::perform(
                    pick_path("Open project folder", Some(start), PickKind::Folder),
                    |r| Msg::Nav(NavMsg::FolderPicked(r)),
                )
            }
            // a folder of this machine
            NavMsg::FolderPicked(Ok(path)) => {
                Task::done(Msg::Nav(NavMsg::OpenProject(ProjectKey::local(path))))
            }
            NavMsg::FolderPicked(Err(e)) => {
                if e != "cancelled" {
                    self.push_event(&e, None);
                }
                Task::none()
            }
            NavMsg::InitProject {
                project,
                name,
                desc,
            } => {
                self.modal = None;
                perform(
                    move || {
                        protoagent_core::store::project_init(
                            &project.path,
                            name.trim(),
                            desc.trim(),
                        )
                        .map(|_| project)
                    },
                    |r| match r {
                        Ok(project) => Msg::Nav(NavMsg::OpenProject(project)),
                        Err(e) => Msg::Nav(NavMsg::ProjectError(format!("{e:#}"))),
                    },
                )
            }
        }
    }
}
