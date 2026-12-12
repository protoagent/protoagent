//! Session operations: open, adopt, start/stop/restart/delete assignments, rail fold/pin.

use crate::*;

/// Session messages, `Msg::Session`.
#[derive(Debug, Clone)]
pub enum SessionMsg {
    /// выбор строки в таблице — детали в инспекторе
    Select {
        project: ProjectKey,
        session: SessionKey,
    },
    OpenTerminal {
        project: ProjectKey,
        session: SessionKey,
    },
    /// a single click on a row: the session in the focused group's preview tab, replacing
    /// the one previewed there (`Workspace::preview`)
    Preview {
        project: ProjectKey,
        session: SessionKey,
    },
    /// open a session in a split beside the focused pane (a new tab when no tab is open)
    OpenBeside {
        project: ProjectKey,
        session: SessionKey,
        axis: pane_grid::Axis,
    },
    NewAdhoc {
        project: ProjectKey,
        agent: String,
    },
    /// a session just made in `project`: placed in the rail after `after`, then opened
    Created {
        project: ProjectKey,
        session: SessionKey,
        after: Option<String>,
    },
    /// разговор из хранилища агента → задание с этим session id → терминал (resume)
    Adopt {
        project: ProjectKey,
        agent: String,
        /// the agent's own conversation id, not ours
        conversation: String,
        title: String,
        /// разговор открыт где-то ещё — продолжить копией (fork), не трогая оригинал
        fork: bool,
    },
    /// a new session from a session's conversation up to one of its messages (the CLI's
    /// uuid), with the source's agent, mode and launch settings; the source runs on
    ForkAt {
        session: SessionKey,
        at: String,
    },
    Restart {
        project: ProjectKey,
        session: SessionKey,
    },
    Delete {
        project: ProjectKey,
        session: SessionKey,
    },
    /// remove an agent conversation shown in History from the agent's store
    DeleteConversation {
        project: ProjectKey,
        agent: String,
        conversation: String,
        title: String,
    },
    /// move a session into the project at `dest` on node `to`
    Move {
        project: ProjectKey,
        session: SessionKey,
        to: NodeId,
        dest: String,
    },
    /// what moving `session` carries, and the local project of its origin
    MovePlanned(
        SessionKey,
        Result<(protoagent_protocol::MovePlan, Option<String>), String>,
    ),
    /// the move of `session` reached a phase
    MoveStep(SessionKey, protoagent_core::client::moves::MovePhase),
    /// the move of `session` ended: the new (project, assignment id) on the target
    Moved(SessionKey, Result<(ProjectKey, String), String>),
    /// stop if running and hide from the lists; data stays, History reopens it
    Close {
        project: ProjectKey,
        session: SessionKey,
    },
    /// Open on a closed session in History: back in the lists, resumed
    Reopen {
        project: ProjectKey,
        session: SessionKey,
    },
    Pin {
        project: ProjectKey,
        session: SessionKey,
        name: String,
    },
    /// set the shown title; empty goes back to the conversation's title
    Rename {
        project: ProjectKey,
        session: SessionKey,
        title: String,
    },
    BudgetApply {
        project: ProjectKey,
        agent: String,
        high: String,
        max: String,
    },
    /// rail project header: fold / unfold its sessions
    ToggleProject(ProjectKey),
    /// ★: pin a project to the top of the rail and Home (or unpin)
    PinProject(ProjectKey),
    /// a session's colour tag from its menu; None clears it
    SetColor(SessionKey, Option<u8>),
    /// the node keeps this session's colour now: the local copy goes
    ColorSaved(SessionKey, Option<u8>),
    /// next (+1) / previous (-1) session in rail tree order (Alt ↑↓, Alt+Shift ↑↓)
    Step(i32),
    /// the node keeps this session order of `project` now, for all its clients
    Ordered {
        project: ProjectKey,
        ids: Vec<String>,
    },
}

/// Hands the session's colour to its node; once it has it, the local copy goes.
pub(crate) fn send_color(session: SessionKey, c: Option<u8>) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    perform(
        move || d.with_conn(|conn| conn.set_color(&id, c)),
        move |r| match r {
            Ok(()) => Msg::Session(SessionMsg::ColorSaved(session, c)),
            // an old daemon: the local copy stays
            Err(e) if protoagent_protocol::is_unknown_request(&e) => Msg::Noop,
            Err(e) => done(Err(e), None),
        },
    )
}

impl App {
    /// A click on a session: its terminal, or beside the focused pane while Shift is held.
    pub(crate) fn open_click(&self, project: ProjectKey, session: SessionKey) -> Msg {
        Msg::Session(if self.shift_held {
            SessionMsg::OpenBeside {
                project,
                session,
                axis: pane_grid::Axis::Vertical,
            }
        } else {
            SessionMsg::Preview { project, session }
        })
    }

    /// The session's colour tag, if the user set one: the node keeps it; a local one stands
    /// for a daemon that cannot, or for one not yet confirmed.
    pub(crate) fn tab_color(&self, session: &SessionKey) -> Option<u8> {
        self.rail.tab_colors.get(&session.id).copied().or_else(|| {
            let live = &self.node(&session.node).live;
            live.info_of(&session.id).and_then(|i| i.color)
        })
    }

    /// Id of the session the rail highlights, if it belongs to `project`.
    fn current_in(&self, project: &ProjectKey) -> Option<String> {
        let s = match self.screen {
            Screen::Terminal => self.ws.focused_key(),
            _ => self.selected.as_ref().map(|(_, s)| s),
        }?;
        let card = self
            .node(&project.node)
            .home
            .cards
            .iter()
            .find(|c| c.key() == *project)?;
        (s.node == project.node && card.assignments.iter().any(|a| a.id == s.id))
            .then(|| s.id.clone())
    }

    /// Hands the manual order of `project` to its node, so every window of every machine lists
    /// it so; until the node has it (an old daemon: for good), `self.rail.order` keeps it.
    pub(crate) fn send_order(&self, project: ProjectKey, ids: Vec<String>) -> Task<Msg> {
        let d = Daemon::for_node(&project.node);
        let (path, sent) = (project.path.clone(), ids.clone());
        perform(
            move || {
                let mut c = d.connect()?;
                protoagent_core::client::daemon::order_assignments(&mut c, &path, sent)
            },
            move |r| match r {
                Ok(()) => Msg::Session(SessionMsg::Ordered { project, ids }),
                Err(e) if protoagent_protocol::is_unknown_request(&e) => Msg::Noop,
                Err(e) => done(Err(e), None),
            },
        )
    }

    pub(crate) fn handle_sessions(&mut self, msg: SessionMsg) -> Task<Msg> {
        match msg {
            SessionMsg::Select { project, session } => {
                // opening a ready session in the inspector takes it out of `needs_me`
                self.mark_seen(&session);
                self.selected = Some((project, session));
                self.layout.inspector_open = true;
                Task::none()
            }
            SessionMsg::OpenBeside {
                project,
                session,
                axis,
            } => {
                self.pending_split = Some(axis);
                self.handle(Msg::Session(SessionMsg::OpenTerminal { project, session }))
            }
            SessionMsg::Preview { project, session } => {
                self.set_overlay(Overlay::Closed);
                self.screen = Screen::Terminal;
                self.ws.preview(&project, &session);
                self.attached(project, session)
            }
            SessionMsg::OpenTerminal { project, session } => {
                self.set_overlay(Overlay::Closed);
                let name = self.name_of(&session);
                self.push_event(
                    &format!("open: {name} · attached with full history"),
                    Some(session.clone()),
                );
                self.screen = Screen::Terminal;
                // уже открыта — переход к панели; иначе новая вкладка или сплит
                let split = self.pending_split.take();
                self.ws.open(&project, &session, split);
                self.attached(project, session)
            }
            SessionMsg::Adopt {
                project,
                agent,
                conversation,
                title,
                fork,
            } => {
                let after = self.current_in(&project);
                let verb = if fork { "fork" } else { "resume" };
                self.push_event(&format!("{verb} {agent} conversation: {title}"), None);
                let args = self.launch.args(&agent);
                let mem_max = self.launch.mem_max.clone();
                let (d, path) = (Daemon::for_node(&project.node), project.path.clone());
                perform(
                    move || {
                        adopt_session(
                            &d,
                            &path,
                            &agent,
                            &conversation,
                            &title,
                            fork,
                            args,
                            mem_max,
                        )
                    },
                    move |r| open_new(&project, after, r),
                )
            }
            SessionMsg::ForkAt { session, at } => {
                let Some((p, a)) = self.find(&session) else {
                    return Task::none();
                };
                if a.agent_session_id.is_empty() {
                    self.push_event("error: fork: no conversation yet", Some(session));
                    return Task::none();
                }
                let project = p.key();
                let after = Some(session.id.clone());
                let spec = protoagent_protocol::NewAssignment {
                    name: format!("{} · fork", a.name.trim()),
                    unique_name: true,
                    agent: a.agent.clone(),
                    adhoc: true,
                    args: a.args.clone(),
                    mem_max: a.mem_max.clone(),
                    headless: a.headless,
                    fork_at: at,
                    ..Default::default()
                };
                let from = a.agent_session_id.clone();
                self.push_event(&format!("fork {}", a.name), Some(session));
                let (d, path) = (Daemon::for_node(&project.node), project.path.clone());
                perform(
                    move || {
                        let mut conn = d.connect_or_start()?;
                        let a = protoagent_core::client::daemon::new_assignment(
                            &mut conn,
                            &path,
                            spec,
                            false,
                            Some(from),
                        )?;
                        Ok((a.id, a.workdir))
                    },
                    move |r| open_new(&project, after, r),
                )
            }
            SessionMsg::NewAdhoc { project, agent } => {
                let after = self.current_in(&project);
                self.push_event(&format!("starting {agent}…"), None);
                let (opts, d) = (self.launch.clone(), Daemon::for_node(&project.node));
                let path = project.path.clone();
                perform(
                    move || new_adhoc_session(&d, &path, &agent, opts),
                    move |r| open_new(&project, after, r),
                )
            }
            SessionMsg::Created {
                project,
                session,
                after,
            } => {
                let ids: Vec<String> = self
                    .node(&project.node)
                    .home
                    .cards
                    .iter()
                    .find(|c| c.key() == project)
                    .map(|c| data::ordered(&c.assignments, self.rail.order.get(&project)))
                    .unwrap_or_default()
                    .iter()
                    .map(|a| a.id.clone())
                    .collect();
                let ids = place_after(ids, &session.id, after.as_deref());
                self.rail.order.insert(project.clone(), ids.clone());
                let send = self.send_order(project.clone(), ids);
                Task::batch([
                    send,
                    self.handle(Msg::Session(SessionMsg::OpenTerminal { project, session })),
                ])
            }
            SessionMsg::Ordered { project, ids } => {
                // a later drag is still on its way: its own reply drops it
                if self.rail.order.get(&project) != Some(&ids) {
                    return Task::none();
                }
                let by_ids = |list: &mut Vec<Assignment>| {
                    list.sort_by_key(|a| ids.iter().position(|x| *x == a.id).map_or(0, |i| i + 1))
                };
                // the lists in hand take the order the node's next answer brings anyway
                let cards = self.nodes.get_mut(&project.node).map(|n| &mut n.home.cards);
                if let Some(c) = cards.and_then(|cs| cs.iter_mut().find(|c| c.key() == project)) {
                    by_ids(&mut c.assignments);
                }
                if let Some(p) = self.states.get_mut(&project) {
                    by_ids(&mut p.assignments);
                }
                self.rail.order.remove(&project);
                Task::none()
            }
            SessionMsg::Restart { project, session } => {
                let name = self.name_of(&session);
                self.push_event(
                    &format!("resume {name}: same agent session id"),
                    Some(session.clone()),
                );
                let refresh = self.refresh_unpushed(&project);
                let d = Daemon::for_node(&session.node);
                let (path, i2) = (project.path, session.id.clone());
                perform(
                    move || {
                        // Restart из терминала работающей сессии = stop + resume
                        if let Ok(mut c) = d.connect() {
                            if c.list()?.iter().any(|i| {
                                i.name == i2 && i.status == protoagent_protocol::Status::Running
                            }) {
                                c.call_stop(&i2)?;
                            }
                        }
                        ensure_and_record(&d, &path, &i2).map(|_| "running".to_string())
                    },
                    move |r| done(r, Some(session)),
                )
                .chain(refresh)
            }
            SessionMsg::Close { project, session } => {
                let name = self.name_of(&session);
                self.ws.close_session(&session);
                if self.screen == Screen::Terminal && self.ws.is_empty() {
                    self.screen = Screen::Project(project.clone());
                }
                if self.selected.as_ref().is_some_and(|(_, s)| *s == session) {
                    self.selected = None;
                }
                let refresh = self.refresh_unpushed(&project);
                let d = Daemon::for_node(&session.node);
                let (path, id) = (project.path, session.id.clone());
                perform(
                    move || {
                        let mut c = d.connect_or_start()?;
                        if c.list()?.iter().any(|i| {
                            i.name == id && i.status == protoagent_protocol::Status::Running
                        }) {
                            c.call_stop(&id)?;
                        }
                        set_closed(&mut c, &path, &id, true)?;
                        Ok(format!(
                            "closed {name}: kept on disk, reopen it from History"
                        ))
                    },
                    move |r| done(r, Some(session)),
                )
                .chain(refresh)
            }
            SessionMsg::Reopen { project, session } => {
                let d = Daemon::for_node(&session.node);
                let (path, id) = (project.path.clone(), session.id.clone());
                perform(
                    move || set_closed(&mut d.connect_or_start()?, &path, &id, false),
                    move |r| match r {
                        Ok(()) => Msg::Session(SessionMsg::Restart { project, session }),
                        Err(e) => done(Err(e), Some(session)),
                    },
                )
            }
            SessionMsg::MovePlanned(session, r) => {
                if let Some(modal::Kind::Move {
                    session: s,
                    to,
                    plan,
                    error,
                    ..
                }) = &mut self.modal
                {
                    if *s == session {
                        match r {
                            Ok((p, dest)) => {
                                *plan = Some(p);
                                // `dest` is the local clone of its origin
                                if to.is_local() && self.fields.name.is_empty() {
                                    self.fields.name = dest.unwrap_or_default();
                                }
                            }
                            Err(e) => *error = Some(e),
                        }
                    }
                }
                Task::none()
            }
            SessionMsg::Move {
                project,
                session,
                to,
                dest,
            } => {
                if let Some(modal::Kind::Move { step, error, .. }) = &mut self.modal {
                    *step = Some((0, String::new()));
                    *error = None;
                }
                move_task(project, session, to, dest)
            }
            SessionMsg::MoveStep(session, phase) => {
                use protoagent_core::client::moves::MovePhase;
                if let MovePhase::Copied(st) = phase {
                    let name = self.name_of(&session);
                    self.push_event(
                        &format!(
                            "move {name}: copied {} KB in {:.1}s ({} KB read, {} KB written)",
                            st.bytes / 1024,
                            st.ms as f64 / 1000.0,
                            st.read_wire / 1024,
                            st.write_wire / 1024
                        ),
                        None,
                    );
                    return Task::none();
                }
                if let Some(modal::Kind::Move {
                    session: s, step, ..
                }) = &mut self.modal
                {
                    if *s == session {
                        *step = Some(match phase {
                            MovePhase::Packing => (0, String::new()),
                            MovePhase::Copying { done, total } => (
                                1,
                                format!("{} / {} MB", done >> 20, total.div_ceil(1 << 20)),
                            ),
                            MovePhase::Starting => (2, String::new()),
                            MovePhase::Copied(_) => (1, String::new()),
                        });
                    }
                }
                Task::none()
            }
            SessionMsg::Moved(session, r) => {
                let open = matches!(&self.modal, Some(modal::Kind::Move { session: s, .. }) if *s == session);
                match r {
                    Ok((dest, id)) => {
                        if open {
                            self.modal = None;
                        }
                        let name = self.name_of(&session);
                        let host = self.node_host(&dest.node);
                        self.push_event(&format!("moved {name} to {host}"), None);
                        Task::batch([
                            self.refresh_unpushed(&dest),
                            self.handle(Msg::Session(SessionMsg::Created {
                                session: dest.session(id),
                                project: dest,
                                after: None,
                            })),
                        ])
                    }
                    Err(e) => {
                        match &mut self.modal {
                            Some(modal::Kind::Move { step, error, .. }) if open => {
                                *step = None;
                                *error = Some(e);
                            }
                            _ => self.push_event(&format!("error: move: {e}"), Some(session)),
                        }
                        Task::none()
                    }
                }
            }
            SessionMsg::DeleteConversation {
                project,
                agent,
                conversation,
                title,
            } => {
                self.modal = None;
                // History is read from this machine's files only, so the delete is local too
                let path = std::path::PathBuf::from(&project.path);
                let profiles = protoagent_core::profiles::load_all(crate::home(), Some(&path)).0;
                let r = protoagent_core::profiles::resolve(&profiles, &agent).and_then(|p| {
                    protoagent_core::detect::delete_session(&p, &project.path, &conversation)
                });
                self.push_event(
                    &match r {
                        Ok(()) => format!("deleted {agent} conversation: {title}"),
                        Err(e) => format!("error: {e:#}"),
                    },
                    None,
                );
                self.refresh(&project)
            }
            SessionMsg::Delete { project, session } => {
                self.modal = None;
                let name = self.name_of(&session);
                self.ws.close_session(&session);
                if self.screen == Screen::Terminal && self.ws.is_empty() {
                    self.screen = Screen::Project(project.clone());
                }
                if self.selected.as_ref().is_some_and(|(_, s)| *s == session) {
                    self.selected = None;
                }
                let refresh = self.refresh_unpushed(&project);
                let d = Daemon::for_node(&session.node);
                let (path, id) = (project.path, session.id);
                perform(
                    move || {
                        let a = protoagent_core::client::daemon::delete_assignment(
                            &mut d.connect_or_start()?,
                            &path,
                            &id,
                        )?;
                        Ok(if a.worktree.is_empty() {
                            format!("deleted {name}: JSON + log + daemon session")
                        } else {
                            format!(
                                "deleted {name}; worktree kept (unsaved work): {} on {}",
                                a.worktree, a.branch
                            )
                        })
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            SessionMsg::Pin {
                project,
                session,
                name,
            } => {
                let n = name.trim().to_string();
                if n.is_empty() {
                    return Task::none();
                }
                self.modal = None;
                let refresh = self.refresh_unpushed(&project);
                let a = self
                    .states
                    .get(&project)
                    .and_then(|p| p.assignments.iter().find(|a| a.id == session.id).cloned());
                let d = Daemon::for_node(&session.node);
                let (path, i2) = (project.path, session.id.clone());
                perform(
                    move || {
                        super::roles::pin_as_role(&d, &path, &i2, &n, a)?;
                        Ok(format!("pinned as \"{n}\": role saved, session id kept"))
                    },
                    move |r| done(r, Some(session)),
                )
                .chain(refresh)
            }
            SessionMsg::Rename {
                project,
                session,
                title,
            } => {
                self.modal = None;
                let refresh = self.refresh_unpushed(&project);
                let d = Daemon::for_node(&session.node);
                let (path, id) = (project.path, session.id.clone());
                perform(
                    move || {
                        let patch = protoagent_protocol::AssignmentPatch {
                            title: Some(title.trim().to_string()),
                            ..Default::default()
                        };
                        protoagent_core::client::daemon::update_assignment(
                            &mut d.connect_or_start()?,
                            &path,
                            &id,
                            patch,
                        )?;
                        Ok("renamed".to_string())
                    },
                    move |r| done(r, Some(session)),
                )
                .chain(refresh)
            }
            SessionMsg::BudgetApply {
                project,
                agent,
                high,
                max,
            } => {
                self.modal = None;
                let d = Daemon::for_node(&project.node);
                let path = project.path.clone();
                let refresh = self.refresh(&project);
                perform(
                    move || {
                        let r = d.with_conn(|c| {
                            protoagent_core::client::daemon::budget_set(
                                c, &path, &agent, &high, &max,
                            )
                        });
                        match r {
                            Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                if d.node().is_local() {
                                    profiles::write_project_budget(&path, &agent, &high, &max)?;
                                } else {
                                    anyhow::bail!(
                                        "this node's daemon cannot edit budgets yet: update it"
                                    );
                                }
                            }
                            other => other?,
                        }
                        Ok(format!(
                            "budget {agent}: memory.high {high} / memory.max {max} — applies on next start"
                        ))
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            SessionMsg::ToggleProject(project) => {
                if !self.rail.collapsed.remove(&project) {
                    self.rail.collapsed.insert(project);
                }
                Task::none()
            }
            SessionMsg::PinProject(project) => {
                if !self.rail.pinned.remove(&project) {
                    self.rail.pinned.insert(project);
                }
                Task::none()
            }
            SessionMsg::SetColor(session, c) => {
                // shortcut: keyed by bare id, so equal ids on two nodes share a colour
                match c {
                    Some(c) => self.rail.tab_colors.insert(session.id.clone(), c),
                    None => self.rail.tab_colors.remove(&session.id),
                };
                self.rail.row_menu = None;
                send_color(session, c)
            }
            SessionMsg::ColorSaved(session, c) => {
                // a later pick is still on its way: its own reply drops it
                if self.rail.tab_colors.get(&session.id).copied() == c {
                    self.rail.tab_colors.remove(&session.id);
                }
                Task::none()
            }
            SessionMsg::Step(d) => {
                let term = self.screen == Screen::Terminal;
                // in the terminal only sessions with an open pane: stepping must not start agents
                let list: Vec<(ProjectKey, SessionKey)> = self
                    .flat_sessions()
                    .into_iter()
                    .filter(|(_, s)| !term || self.ws.terms.contains_key(s))
                    .collect();
                let cur = if term {
                    self.ws.focused_key().cloned()
                } else {
                    self.selected.as_ref().map(|(_, s)| s.clone())
                };
                let Some((project, session)) = step(&list, cur.as_ref(), d).cloned() else {
                    return Task::none();
                };
                if term {
                    self.ws.open(&project, &session, None);
                    self.selected = Some((project, session));
                    return Task::none();
                }
                self.handle(Msg::Session(SessionMsg::Select { project, session }))
            }
        }
    }
}

/// A session just created or adopted on `project`'s node: open its terminal. The daemon
/// answers (id, workdir); the terminal's project is that workdir, as before the keys.
fn open_new(
    project: &ProjectKey,
    after: Option<String>,
    r: anyhow::Result<(String, String)>,
) -> Msg {
    match r {
        Ok((id, path)) => Msg::Session(SessionMsg::Created {
            session: project.session(id),
            project: ProjectKey {
                node: project.node.clone(),
                path,
            },
            after,
        }),
        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
    }
}

/// `ids` with `new` right after `after`; at the end when `after` is not in `ids`.
fn place_after(mut ids: Vec<String>, new: &str, after: Option<&str>) -> Vec<String> {
    ids.retain(|x| x != new);
    let at = after
        .and_then(|a| ids.iter().position(|x| x == a))
        .map_or(ids.len(), |i| i + 1);
    ids.insert(at, new.to_string());
    ids
}

/// The item `d` steps from `cur` in `list`, wrapping; no current item: the first (or last).
pub(crate) fn step<'a, K: PartialEq>(
    list: &'a [(ProjectKey, K)],
    cur: Option<&K>,
    d: i32,
) -> Option<&'a (ProjectKey, K)> {
    let n = list.len() as i32;
    let i = match cur.and_then(|c| list.iter().position(|(_, s)| s == c)) {
        Some(i) => (i as i32 + d).rem_euclid(n.max(1)),
        None if d > 0 => 0,
        None => n - 1,
    };
    list.get(usize::try_from(i).ok()?)
}

pub(crate) fn new_adhoc_session(
    d: &Daemon,
    path: &str,
    agent: &str,
    opts: persist::LaunchOpts,
) -> anyhow::Result<(String, String)> {
    let caps = persist::agent_caps(agent);
    let spec = protoagent_protocol::NewAssignment {
        name: format!("{agent}-{}", &protoagent_core::store::new_id()[..4]),
        unique_name: true,
        agent: agent.to_string(),
        adhoc: true,
        args: opts.args(agent),
        prompt: if caps.user_prompt {
            opts.prompt
        } else {
            String::new()
        },
        worktree: opts.worktree,
        mem_max: opts.mem_max,
        headless: opts.headless && caps.headless,
        ..Default::default()
    };
    // OpenTerminal starts it right after (ensure + the id the daemon assigns)
    let a = protoagent_core::client::daemon::new_assignment(
        &mut d.connect_or_start()?,
        path,
        spec,
        false,
        None,
    )?;
    Ok((a.id, a.workdir))
}

/// Задание для существующего разговора агента: имя — из его заголовка.
/// Тот же session id уже привязан → открываем существующее задание.
/// Moves a session to node `to` off the UI thread: each phase is a message, then the result.
fn move_task(project: ProjectKey, session: SessionKey, to: NodeId, dest: String) -> Task<Msg> {
    Task::run(
        iced::stream::channel(
            8,
            move |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                use iced::futures::SinkExt;
                use protoagent_core::client::moves;
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
                std::thread::spawn(move || {
                    let s = session.clone();
                    let tx2 = tx.clone();
                    let r = (|| -> anyhow::Result<(ProjectKey, String)> {
                        let mut src = Daemon::for_node(&s.node).connect()?;
                        let mut dst = Daemon::for_node(&to).connect_or_start()?;
                        // the names the source's mark and the WIP commit show
                        let name = |n: &NodeId| match n.is_local() {
                            true => moves::this_node_name(),
                            false => n.to_string(),
                        };
                        let (from, to_name) = (name(&s.node), name(&to));
                        let m = moves::MoveReq {
                            workdir: &project.path,
                            key: &s.id,
                            dest: &dest,
                            from: &from,
                            to: &to_name,
                        };
                        let a = moves::move_session(&mut src, &mut dst, &m, |ph| {
                            let _ = tx2.send(Msg::Session(SessionMsg::MoveStep(s.clone(), ph)));
                        })?;
                        let key = ProjectKey {
                            node: to.clone(),
                            path: a.workdir,
                        };
                        Ok((key, a.id))
                    })();
                    let _ = tx.send(Msg::Session(SessionMsg::Moved(
                        session,
                        r.map_err(|e| format!("{e:#}")),
                    )));
                });
                while let Some(m) = rx.recv().await {
                    if out.send(m).await.is_err() {
                        return;
                    }
                }
            },
        ),
        |m| m,
    )
}

/// `fork` — разговор живой в другом приложении: новое задание продолжает его
/// копией (`claude --resume … --fork-session`), оригинал не трогается.
#[allow(clippy::too_many_arguments)]
pub(crate) fn adopt_session(
    d: &Daemon,
    path: &str,
    agent: &str,
    sid: &str,
    title: &str,
    fork: bool,
    args: Vec<String>,
    mem_max: String,
) -> anyhow::Result<(String, String)> {
    let mut conn = d.connect_or_start()?;
    if !fork {
        if let Ok(list) = protoagent_core::client::daemon::assignments(&mut conn, path) {
            if let Some(a) = list.into_iter().find(|a| a.agent_session_id == sid) {
                return Ok((a.id, a.workdir));
            }
        }
    }
    let spec = protoagent_protocol::NewAssignment {
        name: adopt_name(agent, sid, title, fork),
        unique_name: true,
        agent: agent.to_string(),
        // у форка свой id — его найдёт discovery демона и запишет сюда
        agent_session_id: if fork { String::new() } else { sid.to_string() },
        // роль назначает пользователь (Pin), открытый разговор — без роли
        adhoc: true,
        args,
        mem_max,
        ..Default::default()
    };
    let a = protoagent_core::client::daemon::new_assignment(
        &mut conn,
        path,
        spec,
        false,
        fork.then(|| sid.to_string()),
    )?;
    Ok((a.id, a.workdir))
}

/// Name of an adopted conversation: its title, at most 32 chars; the daemon makes it unique.
pub(crate) fn adopt_name(agent: &str, sid: &str, title: &str, fork: bool) -> String {
    let title = if fork {
        format!("{} · fork", title.trim())
    } else {
        title.to_string()
    };
    let base: String = title.trim().chars().take(32).collect();
    let base = base.trim();
    if base.is_empty() {
        format!("{agent}-{}", sid.chars().take(8).collect::<String>())
    } else {
        base.to_string()
    }
}

/// ensure сессии; id, назначенный демоном, записывается в задание.
pub(crate) fn ensure_and_record(d: &Daemon, workdir: &str, key: &str) -> anyhow::Result<()> {
    protoagent_core::client::daemon::open_assignment(&mut d.connect_or_start()?, workdir, key)?;
    Ok(())
}

/// Looking at a session must not restart it: a failed one keeps its state and output until
/// an explicit Restart (`RestartAssignment`).
pub(crate) fn ensure_unless_failed(d: &Daemon, workdir: &str, key: &str) -> anyhow::Result<()> {
    let mut c = d.connect_or_start()?;
    if !has_failed(&c.list()?, key) {
        protoagent_core::client::daemon::open_assignment(&mut c, workdir, key)?;
    }
    Ok(())
}

/// Opening a pane: start the session only if the daemon has none under `key`. A stopped
/// one shows its history; only a key in the pane resumes it (termworker).
pub(crate) fn ensure_listed(d: &Daemon, workdir: &str, key: &str) -> anyhow::Result<()> {
    let mut c = d.connect_or_start()?;
    if !is_listed(&c.list()?, key) {
        protoagent_core::client::daemon::open_assignment(&mut c, workdir, key)?;
    }
    Ok(())
}

fn is_listed(sessions: &[protoagent_protocol::SessionInfo], name: &str) -> bool {
    sessions.iter().any(|i| i.name == name)
}

fn has_failed(sessions: &[protoagent_protocol::SessionInfo], name: &str) -> bool {
    use protoagent_protocol::Status;
    sessions
        .iter()
        .any(|i| i.name == name && i.status == Status::Failed)
}

/// Close (true) or reopen (false) an assignment through the daemon.
fn set_closed(
    c: &mut protoagent_protocol::client::Connection,
    path: &str,
    id: &str,
    closed: bool,
) -> anyhow::Result<()> {
    let patch = protoagent_protocol::AssignmentPatch {
        closed: Some(closed),
        ..Default::default()
    };
    protoagent_core::client::daemon::update_assignment(c, path, id, patch)?;
    Ok(())
}

impl App {
    /// A session just took its place in a group: it becomes the selection, the node keeps it
    /// listed, its project refreshes.
    pub(crate) fn attached(&mut self, project: ProjectKey, session: SessionKey) -> Task<Msg> {
        let refresh = self.refresh(&project);
        let (path, id, d) = (
            project.path.clone(),
            session.id.clone(),
            Daemon::for_node(&session.node),
        );
        self.selected = Some((project, session.clone()));
        Task::batch([
            perform(
                move || ensure_listed(&d, &path, &id).map(|_| String::new()),
                move |r| done(r, Some(session)),
            ),
            refresh,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_goes_after_the_current_one() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let abc = ids(&["a", "b", "c"]);
        assert_eq!(
            place_after(abc.clone(), "n", Some("b")),
            ids(&["a", "b", "n", "c"])
        );
        assert_eq!(
            place_after(abc.clone(), "n", None),
            ids(&["a", "b", "c", "n"])
        );
        // the current one is in another project: the end
        assert_eq!(
            place_after(abc.clone(), "n", Some("x")),
            ids(&["a", "b", "c", "n"])
        );
        // a refreshed card already lists the new one: no duplicate
        assert_eq!(
            place_after(ids(&["a", "n", "b"]), "n", Some("b")),
            ids(&["a", "b", "n"])
        );
    }

    #[test]
    fn only_a_failed_session_skips_ensure() {
        use protoagent_protocol::{SessionInfo, Status};
        let s = |name: &str, status| SessionInfo {
            name: name.into(),
            status,
            ..Default::default()
        };
        let list = [s("f", Status::Failed), s("d", Status::Stopped)];
        assert!(has_failed(&list, "f"));
        assert!(!has_failed(&list, "d"));
        assert!(!has_failed(&list, "new"));
        // opening a pane leaves a stopped session as it is, starts only an unknown one
        assert!(is_listed(&list, "d") && is_listed(&list, "f"));
        assert!(!is_listed(&list, "new"));
    }

    #[test]
    fn step_wraps_and_starts_at_the_ends() {
        let p = ProjectKey::local("/p");
        let l: Vec<_> = ["a", "b", "c"].map(|x| (p.clone(), p.session(x))).into();
        let at = |id: &str| Some(p.session(id));
        let id = |x: Option<&(ProjectKey, SessionKey)>| x.map(|x| x.1.id.clone());
        assert_eq!(id(step(&l, at("c").as_ref(), 1)).as_deref(), Some("a"));
        assert_eq!(id(step(&l, at("a").as_ref(), -1)).as_deref(), Some("c"));
        assert_eq!(id(step(&l, None, -1)).as_deref(), Some("c"));
        assert_eq!(id(step(&l, at("gone").as_ref(), 1)).as_deref(), Some("a"));
        assert!(step::<SessionKey>(&[], None, 1).is_none());
    }

    #[test]
    fn adopt_names() {
        assert_eq!(
            adopt_name("opencode", "ses_1", " Проверка работы ", false),
            "Проверка работы"
        );
        assert_eq!(adopt_name("claude", "s", "Plan", true), "Plan · fork");
        assert_eq!(
            adopt_name("opencode", "ses_123456789", "  ", false),
            "opencode-ses_1234"
        );
        assert_eq!(adopt_name("a", "s", &"x".repeat(40), false).len(), 32);
    }

    /// A failed move shows its reason in the open dialog and gives the form back; a plan
    /// does not overwrite a path the user already typed.
    #[test]
    fn move_dialog_takes_the_plan_and_the_failure() {
        let mut app = App::default();
        let (project, session) = (
            ProjectKey {
                node: NodeId::new("gpu"),
                path: "/p".into(),
            },
            SessionKey {
                node: NodeId::new("gpu"),
                id: "a".into(),
            },
        );
        app.modal = Some(modal::Kind::Move {
            project,
            session: session.clone(),
            name: "a".into(),
            to: NodeId::local(),
            targets: vec![(NodeId::local(), "here".into())],
            projects: Vec::new(),
            plan: None,
            step: Some((1, String::new())),
            error: None,
        });
        app.fields.name = "/typed".into();
        let plan = protoagent_protocol::MovePlan {
            agent_session_id: "sid".into(),
            remote: String::new(),
            branch: String::new(),
            dirty: false,
            bytes: 0,
        };
        let _ = app.handle_sessions(SessionMsg::MovePlanned(
            session.clone(),
            Ok((plan, Some("/found".into()))),
        ));
        assert_eq!(app.fields.name, "/typed");
        let _ = app.handle_sessions(SessionMsg::Moved(session, Err("busy".into())));
        let Some(modal::Kind::Move {
            plan, step, error, ..
        }) = &app.modal
        else {
            panic!("the dialog stays open");
        };
        assert!(plan.is_some());
        assert_eq!((step, error.as_deref()), (&None, Some("busy")));
    }
}
