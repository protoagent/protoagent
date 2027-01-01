//! Session operations: open, adopt, start/stop/restart/delete assignments, rail fold/pin.

use crate::*;

mod moving;
mod spawn;

pub(crate) use spawn::*;

/// Session messages, `Msg::Session`.
#[derive(Debug, Clone)]
pub enum SessionMsg {
    /// selecting a table row shows its details in the inspector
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
    /// open or close the rail project header's `+` 1-click client strip
    ToggleQuickLaunch(ProjectKey),
    /// launch a project entity (skill/command/agent) on the user's default agent
    RunEntity {
        project: ProjectKey,
        name: String,
        token: String,
        role_id: Option<String>,
        scoped: bool,
    },
    /// a session just made in `project`: placed in the rail after `after`, then opened
    Created {
        project: ProjectKey,
        session: SessionKey,
        after: Option<String>,
    },
    /// conversation from the agent store → assignment with this session id → terminal (resume)
    Adopt {
        project: ProjectKey,
        agent: String,
        /// the agent's own conversation id, not ours
        conversation: String,
        title: String,
        /// conversation is open elsewhere — continue as a fork without touching the original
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
    /// rail / history: expand / collapse a pipeline run's step sessions
    ToggleRun(ProjectKey, String),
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
            // an old daemon keeps no colour: clearing is done; setting keeps the local copy
            Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                if c.is_none() {
                    Msg::Session(SessionMsg::ColorSaved(session, None))
                } else {
                    Msg::Noop
                }
            }
            Err(e) => done(Err(e), None),
        },
    )
}

impl App {
    /// A click on a session: its terminal, or beside the focused pane while Shift is held.
    pub(crate) fn open_click(&self, project: ProjectKey, session: SessionKey) -> Msg {
        Msg::Session(if self.keys.shift_held {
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
        if session.is_tool_tab() {
            return None;
        }
        if let Some(&c) = self.rail.tab_colors.get(session) {
            return Some(c);
        }
        if self.rail.tab_colors_cleared.contains_key(session) {
            return None;
        }
        let live = &self.node(&session.node).live;
        live.info_of(&session.id).and_then(|i| i.color)
    }

    /// Id of the session the rail highlights, if it belongs to `project`.
    fn current_in(&self, project: &ProjectKey) -> Option<String> {
        let s = if self.terminal_focused() {
            self.ws.focused_key()
        } else {
            self.selected.as_ref().map(|(_, s)| s)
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
                // already open — focus its pane; otherwise open a new tab or split
                let split = self.pending_split.take();
                self.ws.open(&project, &session, split);
                self.sync_feed_views();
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
                let args = self.launch.opts.args(&agent);
                let mem_max = self.launch.opts.mem_max.clone();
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
            SessionMsg::ToggleQuickLaunch(project) => {
                self.rail.quick_launch = if self.rail.quick_launch.as_ref() == Some(&project) {
                    None
                } else {
                    Some(project)
                };
                Task::none()
            }
            SessionMsg::NewAdhoc { project, agent } => {
                self.rail.quick_launch = None;
                let after = self.current_in(&project);
                self.push_event(&format!("starting {agent}…"), None);
                let mut opts = self.launch.opts.clone();
                opts.sanitize_for_agent(&agent);
                let d = Daemon::for_node(&project.node);
                let path = project.path.clone();
                perform(
                    move || new_adhoc_session(&d, &path, &agent, opts),
                    move |r| open_new(&project, after, r),
                )
            }
            SessionMsg::RunEntity {
                project,
                name,
                token,
                role_id,
                scoped,
            } => {
                let after = self.current_in(&project);
                let agent = self.launch.agent.clone();
                self.push_event(&format!("running {name} on {agent}…"), None);
                let spec = entity_run_assignment(
                    &name,
                    &agent,
                    self.launch.opts.clone(),
                    token,
                    role_id,
                    scoped,
                );
                let d = Daemon::for_node(&project.node);
                let path = project.path.clone();
                perform(
                    move || {
                        let a = protoagent_core::client::daemon::new_assignment(
                            &mut d.connect_or_start()?,
                            &path,
                            spec,
                            false,
                            None,
                        )?;
                        Ok((a.id, a.workdir))
                    },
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
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.resume_err = None;
                }
                let refresh = self.refresh_unpushed(&project);
                let d = Daemon::for_node(&session.node);
                let (path, i2) = (project.path, session.id.clone());
                perform(
                    move || {
                        // Restart from the terminal of a running session = stop + resume
                        if let Ok(mut c) = d.connect() {
                            if c.list()?.iter().any(|i| {
                                i.name == i2 && i.status == protoagent_protocol::Status::Running
                            }) {
                                c.call_stop(&i2)?;
                            }
                        }
                        ensure_and_record(&d, &path, &i2)
                    },
                    move |r| restart_result(r, session),
                )
                .chain(refresh)
            }
            SessionMsg::Close { project, session } => {
                let prev = self.ws.focused_key().cloned();
                let closed_pane = self.ws.locate(&session).map(|(at, _)| at);
                let name = self.name_of(&session);
                self.tab_drag.menu = None;
                self.ws.close_session(&session);
                if let Some(at) = closed_pane {
                    self.ensure_live_active_tab(at);
                }
                self.activity.remove(&session);
                self.activity_lru.retain(|k| *k != session);
                if self.screen == Screen::Terminal
                    && self.ws.area(crate::workspace::Win::Main).is_none()
                {
                    self.screen = Screen::Project(project.clone());
                }
                if self.selected.as_ref().is_some_and(|(_, s)| *s == session) {
                    self.selected = None;
                }
                let focus_task = self.unfocus_for_pane(prev.as_ref());
                let refresh = self.refresh_unpushed(&project);
                let d = Daemon::for_node(&session.node);
                let (path, id) = (project.path, session.id.clone());
                let daemon_task = perform(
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
                );
                Task::batch([focus_task, daemon_task.chain(refresh)])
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
            m @ (SessionMsg::MovePlanned(..)
            | SessionMsg::Move { .. }
            | SessionMsg::MoveStep(..)
            | SessionMsg::Moved(..)) => self.handle_move(m),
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
                self.activity.remove(&session);
                self.activity_lru.retain(|k| *k != session);
                self.rail.tab_colors.remove(&session);
                self.rail.tab_colors_cleared.remove(&session);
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
            SessionMsg::ToggleRun(project, run) => {
                let k = (project, run);
                if !self.rail.expanded_runs.remove(&k) {
                    self.rail.expanded_runs.insert(k);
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
                self.rail.row_menu = None;
                self.tab_drag.menu = None;
                if session.is_tool_tab() {
                    return Task::none();
                }
                match c {
                    Some(c) => {
                        self.rail.tab_colors_cleared.remove(&session);
                        self.rail.tab_colors.insert(session.clone(), c);
                    }
                    None => {
                        let had_local = self.rail.tab_colors.remove(&session).is_some();
                        let daemon_has_color = self
                            .node(&session.node)
                            .live
                            .info_of(&session.id)
                            .is_some_and(|i| i.color.is_some());
                        // `ready_to_clear` is false when only an in-flight local pick was cleared,
                        // so a pre-RPC `color: None` watch update cannot drop the tombstone before
                        // the delayed `Some(c)` watch update arrives.
                        if daemon_has_color || had_local {
                            self.rail
                                .tab_colors_cleared
                                .insert(session.clone(), daemon_has_color);
                        }
                    }
                }
                send_color(session, c)
            }
            SessionMsg::ColorSaved(session, c) => {
                // Keep the optimistic colour until the watch confirms it to prevent a 1-frame
                // flicker when `ColorSaved` arrives before `DaemonMsg::Sessions` (and for older
                // daemons that never persist colour).
                match c {
                    Some(c) => {
                        let confirmed = self
                            .node(&session.node)
                            .live
                            .info_of(&session.id)
                            .and_then(|i| i.color)
                            == Some(c);
                        if confirmed && self.rail.tab_colors.get(&session).copied() == Some(c) {
                            self.rail.tab_colors.remove(&session);
                        }
                    }
                    None => {
                        let cleared_on_node = self
                            .node(&session.node)
                            .live
                            .info_of(&session.id)
                            .is_none_or(|i| i.color.is_none());
                        if let Some(ready) = self.rail.tab_colors_cleared.get_mut(&session) {
                            if cleared_on_node {
                                self.rail.tab_colors_cleared.remove(&session);
                            } else {
                                *ready = true;
                            }
                        }
                    }
                }
                Task::none()
            }
            SessionMsg::Step(d) => {
                let term = self.terminal_focused();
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
                    self.sync_feed_views();
                    self.selected = Some((project, session));
                    return Task::none();
                }
                self.handle(Msg::Session(SessionMsg::Select { project, session }))
            }
        }
    }
}

fn restart_result(r: anyhow::Result<()>, session: SessionKey) -> Msg {
    match r {
        Ok(_) => Msg::Term(TermMsg::ResumeErr(session, None)),
        Err(e) => Msg::Term(TermMsg::ResumeErr(session, Some(format!("{e:#}")))),
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
