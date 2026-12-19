//! Control requests from the feed to the headless agent: effort, permission mode, model,
//! stop (turn and background task), MCP status and rewind; and their replies.

use super::*;

impl App {
    pub(in crate::app) fn handle_feed_control(&mut self, msg: TermMsg) -> Task<Msg> {
        match msg {
            TermMsg::FeedSetModel(session, model) => {
                let kind = self
                    .find(&session)
                    .map(|(_, a)| protoagent_core::agent::AgentKind::from_name(&a.agent));
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.model = Some(model.clone());
                    if kind.is_some_and(|k| !k.model_supports_effort(&model)) {
                        t.effort = None;
                    }
                    if kind.is_some_and(|k| !k.model_has_sub_roles(&model)) {
                        t.sub_models.clear();
                    }
                }
                let Some((p, a)) = self.find(&session) else {
                    return Task::none();
                };
                let kind =
                    kind.unwrap_or_else(|| protoagent_core::agent::AgentKind::from_name(&a.agent));
                feed_strategy::for_agent(kind).set_model(session, &p.path, a, model)
            }
            TermMsg::FeedSetEffort(session, level) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.effort = Some(level.clone());
                }
                let Some((p, a)) = self.find(&session) else {
                    return Task::none();
                };
                let kind = protoagent_core::agent::AgentKind::from_name(&a.agent);
                feed_strategy::for_agent(kind).set_effort(session, &p.path, a, level)
            }
            TermMsg::FeedSetSubModel(session, role, model) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if model.is_empty() {
                        t.sub_models.remove(&role);
                    } else {
                        t.sub_models.insert(role, model.clone());
                    }
                }
                let Some((p, a)) = self.find(&session) else {
                    return Task::none();
                };
                let kind = protoagent_core::agent::AgentKind::from_name(&a.agent);
                feed_strategy::for_agent(kind).set_sub_model(session, &p.path, a, role, model)
            }
            TermMsg::FeedEffortSet(session, level, res) => {
                if let Err(e) = res {
                    if let Some(t) = self.ws.terms.get_mut(&session) {
                        if t.effort.as_deref() == Some(level.as_str()) {
                            t.effort = None;
                        }
                    }
                    self.push_event(&format!("error: effort: {e}"), Some(session));
                }
                Task::none()
            }
            TermMsg::FeedCycleMode(session) => {
                let Some(t) = self.ws.terms.get(&session) else {
                    return Task::none();
                };
                let feed_mode = t
                    .shared
                    .lock()
                    .unwrap()
                    .feed
                    .lock()
                    .unwrap()
                    .feed()
                    .permission_mode
                    .clone();
                let cur = t.mode.as_deref().unwrap_or(&feed_mode);
                let next = crate::views::feed::composer::next_mode(cur, t.supports_auto_mode);
                let r = serde_json::json!({"subtype": "set_permission_mode", "mode": next});
                control(session, r, TermMsg::FeedControlled)
            }
            TermMsg::FeedStop(session) => {
                match self.ws.terms.get_mut(&session) {
                    Some(t) if !t.stopping => t.stopping = true,
                    _ => return Task::none(),
                }
                let kind = self
                    .find(&session)
                    .map_or(protoagent_core::agent::AgentKind::Generic, |(_, a)| {
                        protoagent_core::agent::AgentKind::from_name(&a.agent)
                    });
                feed_strategy::for_agent(kind).stop(session)
            }
            TermMsg::FeedStopped(session, r) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.stopping = false;
                }
                if let Err(e) = r {
                    self.push_event(&format!("error: stop: {e}"), Some(session));
                }
                Task::none()
            }
            TermMsg::FeedStopTask(session, task_id) => {
                let Some(t) = self.ws.terms.get_mut(&session) else {
                    return Task::none();
                };
                if !t.stopping_tasks.insert(task_id.clone()) {
                    return Task::none();
                }
                let req = serde_json::json!({"subtype": "stop_task", "task_id": task_id});
                let tid = task_id;
                control(session, req, move |s, r| {
                    TermMsg::FeedTaskStopped(s, tid, r)
                })
            }
            TermMsg::FeedTaskStopped(session, task_id, res) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.stopping_tasks.remove(&task_id);
                }
                if let Err(e) = res {
                    self.push_event(&format!("error: stop task: {e}"), Some(session));
                }
                Task::none()
            }
            TermMsg::FeedMcpToggle(session) => {
                let opened = match self.ws.terms.get_mut(&session) {
                    Some(t) => {
                        t.mcp_open = !t.mcp_open;
                        t.mcp_open
                    }
                    None => return Task::none(),
                };
                if opened {
                    let req = serde_json::json!({"subtype": "mcp_status"});
                    control(session, req, TermMsg::FeedMcpLoaded)
                } else {
                    Task::none()
                }
            }
            TermMsg::FeedMcpLoaded(session, res) => {
                if let Ok(v) = res {
                    let servers = extract_mcp_servers(&v);
                    if !servers.is_empty() {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            t.mcp_servers = servers;
                        }
                    }
                }
                Task::none()
            }
            TermMsg::FeedModels(session) => {
                let supports_live = self.find(&session).is_some_and(|(_, a)| {
                    let kind = protoagent_core::agent::AgentKind::from_name(&a.agent);
                    feed_strategy::for_agent(kind).supports_live_catalog()
                });
                if !supports_live
                    || !self
                        .ws
                        .terms
                        .get(&session)
                        .is_some_and(|t| t.models.is_empty())
                {
                    return Task::none();
                }
                let init = serde_json::json!({"subtype": "initialize"});
                control(session, init, TermMsg::FeedModelsLoaded)
            }
            TermMsg::FeedModelsLoaded(session, r) => {
                match r {
                    Ok(v) => {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            t.models = crate::views::feed::models(&v);
                            t.supports_auto_mode = v["models"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|m| m["supportsAutoMode"].as_bool().unwrap_or(false));
                            let cmds = crate::views::feed::commands(&v);
                            if !cmds.is_empty() {
                                t.commands = cmds;
                            }
                        }
                    }
                    Err(e) => self.push_event(&format!("error: models: {e}"), Some(session)),
                }
                Task::none()
            }
            TermMsg::FeedControl(session, request) => {
                control(session, request, TermMsg::FeedControlled)
            }
            TermMsg::FeedControlled(session, r) => {
                match r {
                    Ok(v) => {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            if let Some(m) = v["model"].as_str() {
                                t.model = Some(m.to_string());
                            }
                            if let Some(m) = v["mode"].as_str() {
                                t.mode = Some(m.to_string());
                            }
                        }
                    }
                    Err(e) => self.push_event(&format!("error: {e}"), Some(session)),
                }
                Task::none()
            }
            TermMsg::FeedRewind(session, uuid, dry) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.rewind = dry.then(|| (uuid.clone(), None));
                }
                let mut r = serde_json::json!({"subtype": "rewind_files", "user_message_id": uuid});
                if dry {
                    r["dry_run"] = true.into();
                }
                control(session, r, move |s, r| {
                    TermMsg::FeedRewound(s, uuid, dry, r)
                })
            }
            TermMsg::FeedRewound(session, uuid, dry, r) => {
                let Some(t) = self.ws.terms.get_mut(&session) else {
                    return Task::none();
                };
                match r {
                    // a dry run for a message since left (another click, Cancel) is dropped
                    Ok(v) if dry => {
                        if t.rewind.as_ref().is_some_and(|(u, _)| *u == uuid) {
                            t.rewind = Some((uuid, Some(v)));
                        }
                    }
                    Ok(_) => self.push_event("files restored", Some(session)),
                    Err(e) => {
                        t.rewind = None;
                        self.push_event(&format!("error: rewind: {e}"), Some(session));
                    }
                }
                Task::none()
            }
            TermMsg::FeedRewindCancel(session) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.rewind = None;
                }
                Task::none()
            }
            _ => unreachable!("routed by handle_term"),
        }
    }
}

/// Interrupts a session either via `control_request` (`use_control = true`) or SIGINT.
pub(super) fn stop_session(session: SessionKey, use_control: bool) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    perform(
        move || {
            d.with_conn(|c| {
                if use_control {
                    c.interrupt(&id)
                } else {
                    c.signal(&id, 2)
                }
            })
        },
        move |r| {
            Msg::Term(TermMsg::FeedStopped(
                session,
                r.map_err(|e| format!("{e:#}")),
            ))
        },
    )
}

/// Updates a non-`control_requests` assignment's CLI `args` on its daemon and restarts the
/// session so it resumes the same conversation with the new model / effort.
pub(super) fn apply_args_and_restart<F>(
    session: SessionKey,
    workdir: String,
    args: Vec<String>,
    wrap: F,
) -> Task<Msg>
where
    F: FnOnce(SessionKey, Result<(), String>) -> TermMsg + Send + 'static,
{
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    perform(
        move || {
            d.with_conn(|c| {
                protoagent_core::client::daemon::update_assignment(
                    c,
                    &workdir,
                    &id,
                    protoagent_protocol::AssignmentPatch {
                        args: Some(args),
                        ..Default::default()
                    },
                )?;
                c.call(&protoagent_protocol::Request::Restart {
                    name: id.clone(),
                    profile: None,
                })?;
                Ok(())
            })
            .map_err(|e| format!("{e:#}"))
        },
        move |r| Msg::Term(wrap(session, r)),
    )
}
