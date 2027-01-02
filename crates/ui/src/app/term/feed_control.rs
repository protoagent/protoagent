//! Control requests from the feed to the headless agent: effort, permission mode, model,
//! stop (turn and background task), MCP status and rewind; and their replies.

use super::*;

/// Dispatches an ACP prompt (uploading any inline images via `BlobPut` first) on a worker thread.
pub(super) fn dispatch_acp_prompt(
    session: SessionKey,
    mut pending: crate::workspace::PendingPrompt,
) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    perform(
        move || {
            d.with_conn(|c| {
                for (mime, b64) in pending.inline_imgs {
                    pending.uploaded.push(c.blob_put(&id, &mime, &b64)?);
                }
                c.session_prompt_or_fallback(
                    &id,
                    &pending.text,
                    pending.uploaded,
                    pending.legacy_fallback.as_deref(),
                )
            })
        },
        move |r| {
            Msg::Term(TermMsg::FeedPromptSent(
                session,
                r.map_err(|e| format!("{e:#}")),
            ))
        },
    )
}

/// Appends one `Request::BlobGet` slice with offset deduplication and incremental UTF-8 decoding.
fn apply_blob_slice(
    entry: &mut crate::workspace::ExpandedBlob,
    offset: u64,
    val: &serde_json::Value,
) {
    if offset != entry.next_offset {
        return;
    }
    let chunk_bytes: Vec<u8> =
        if let Some(b64) = val.get("data_b64").and_then(serde_json::Value::as_str) {
            use base64::Engine;
            match base64::engine::general_purpose::STANDARD.decode(b64) {
                Ok(bytes) => bytes,
                Err(_) => return,
            }
        } else if let Some(txt) = val.get("text").and_then(serde_json::Value::as_str) {
            txt.as_bytes().to_vec()
        } else {
            val.to_string().into_bytes()
        };
    let raw_len = chunk_bytes.len() as u64;
    let total_bytes = val
        .get("total_bytes")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(entry.next_offset.saturating_add(raw_len));
    let eof = val
        .get("eof")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
        || entry.next_offset.saturating_add(raw_len) >= total_bytes;

    entry.utf8_tail.extend_from_slice(&chunk_bytes);
    let mut rest = entry.utf8_tail.as_slice();
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                entry.text.push_str(s);
                rest = &[];
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    if let Ok(s) = std::str::from_utf8(&rest[..valid]) {
                        entry.text.push_str(s);
                    }
                    rest = &rest[valid..];
                }
                match e.error_len() {
                    Some(bad_len) => {
                        entry.text.push('\u{FFFD}');
                        rest = &rest[bad_len..];
                    }
                    None if eof => {
                        entry.text.push_str(&String::from_utf8_lossy(rest));
                        rest = &[];
                    }
                    None => break,
                }
            }
        }
    }
    entry.utf8_tail = rest.to_vec();
    entry.next_offset = entry.next_offset.saturating_add(raw_len);
    entry.total_bytes = entry.total_bytes.max(total_bytes);
    entry.eof = eof;
}

impl App {
    pub(in crate::app) fn handle_feed_control(&mut self, msg: TermMsg) -> Task<Msg> {
        match msg {
            TermMsg::FeedSetModel(session, model) => {
                let kind = self.find(&session).map(|(p, a)| p.resolved_kind(a));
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
                let kind = kind.unwrap_or_else(|| p.resolved_kind(a));
                let acp_opts = self.ws.terms.get(&session).and_then(|t| {
                    let s = t.shared.lock().unwrap();
                    let f = s.feed.lock().unwrap();
                    f.feed()
                        .capabilities
                        .as_ref()
                        .map(|_| f.feed().config_options.clone())
                });
                if let Some(opts) = acp_opts {
                    let req = feed_strategy::AcpFeedStrategy::config_control(&opts, "model", model);
                    return control(session, req, TermMsg::FeedControlled);
                }
                feed_strategy::for_transport(None, kind).set_model(kind, session, &p.path, a, model)
            }
            TermMsg::FeedSetEffort(session, level) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.effort = Some(level.clone());
                }
                let Some((p, a)) = self.find(&session) else {
                    return Task::none();
                };
                let kind = p.resolved_kind(a);
                let acp_opts = self.ws.terms.get(&session).and_then(|t| {
                    let s = t.shared.lock().unwrap();
                    let f = s.feed.lock().unwrap();
                    f.feed()
                        .capabilities
                        .as_ref()
                        .map(|_| f.feed().config_options.clone())
                });
                if let Some(opts) = acp_opts {
                    let cat = if opts.iter().any(|o| o.category == "thought_level") {
                        "thought_level"
                    } else {
                        "effort"
                    };
                    let req =
                        feed_strategy::AcpFeedStrategy::config_control(&opts, cat, level.clone());
                    return control(session, req, move |s, r| {
                        TermMsg::FeedEffortSet(s, level, r)
                    });
                }
                feed_strategy::for_transport(None, kind)
                    .set_effort(kind, session, &p.path, a, level)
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
                let kind = p.resolved_kind(a);
                feed_strategy::for_agent(kind).set_sub_model(kind, session, &p.path, a, role, model)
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
                let r = protoagent_protocol::SessionControl::SetPermissionMode {
                    mode: next.to_string(),
                };
                control(session, r, TermMsg::FeedControlled)
            }
            TermMsg::FeedStop(session) => {
                let is_acp = match self.ws.terms.get_mut(&session) {
                    Some(t) if !t.stopping => {
                        t.stopping = true;
                        let s = t.shared.lock().unwrap();
                        let f = s.feed.lock().unwrap();
                        f.feed().capabilities.is_some()
                    }
                    _ => return Task::none(),
                };
                let kind = self
                    .find(&session)
                    .map_or(protoagent_core::agent::AgentKind::Generic, |(p, a)| {
                        p.resolved_kind(a)
                    });
                let transport =
                    is_acp.then_some(protoagent_protocol::agent::HeadlessTransport::Acp);
                feed_strategy::for_transport(transport, kind).stop(session)
            }
            TermMsg::FeedStopped(session, r) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.stopping = false;
                    if r.is_ok() {
                        t.queued.clear();
                    }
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
                let req = protoagent_protocol::SessionControl::StopTask {
                    task_id: task_id.clone(),
                };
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
                    let req = protoagent_protocol::SessionControl::McpStatus;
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
                let supports_live = self.find(&session).is_some_and(|(p, a)| {
                    feed_strategy::for_agent(p.resolved_kind(a)).supports_live_catalog()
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
                let init = protoagent_protocol::SessionControl::Initialize;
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
                let r = protoagent_protocol::SessionControl::RewindFiles {
                    user_message_id: uuid.clone(),
                    dry_run: dry,
                };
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
                    Ok(_) => {
                        t.queued.clear();
                        self.push_event("files restored", Some(session));
                    }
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
            TermMsg::FeedBlobGet {
                session,
                sha256,
                offset,
                limit,
            } => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    let entry = t.expanded_blobs.entry(sha256.clone()).or_insert_with(|| {
                        crate::workspace::ExpandedBlob {
                            text: String::new(),
                            next_offset: 0,
                            total_bytes: 0,
                            eof: false,
                            pending_offset: None,
                            utf8_tail: Vec::new(),
                        }
                    });
                    if entry.pending_offset == Some(offset) || offset < entry.next_offset {
                        return Task::none();
                    }
                    entry.pending_offset = Some(offset);
                }
                super::requests::blob_get(session, sha256, offset, limit)
            }
            TermMsg::FeedBlobLoaded {
                session,
                sha256,
                offset,
                result,
            } => {
                match result {
                    Ok(val) => {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            let entry = t.expanded_blobs.entry(sha256).or_insert_with(|| {
                                crate::workspace::ExpandedBlob {
                                    text: String::new(),
                                    next_offset: 0,
                                    total_bytes: 0,
                                    eof: false,
                                    pending_offset: None,
                                    utf8_tail: Vec::new(),
                                }
                            });
                            entry.pending_offset = None;
                            apply_blob_slice(entry, offset, &val);
                        }
                    }
                    Err(e) => {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            if let Some(entry) = t.expanded_blobs.get_mut(&sha256) {
                                entry.pending_offset = None;
                            }
                        }
                        self.push_event(&format!("error: blob {sha256}: {e}"), Some(session));
                    }
                }
                Task::none()
            }
            TermMsg::FeedBlobPut {
                session,
                mime,
                data_b64,
            } => {
                if let Some(t) = self.ws.terms.get(&session) {
                    let s = t.shared.lock().unwrap();
                    let f = s.feed.lock().unwrap();
                    if f.feed().capabilities.is_some()
                        && !feed_strategy::AcpFeedStrategy::can_attach_images(
                            f.feed().capabilities.as_ref(),
                        )
                    {
                        drop(f);
                        drop(s);
                        self.push_event(
                            "error: agent does not advertise image attachment capability",
                            Some(session),
                        );
                        return Task::none();
                    }
                }
                super::requests::blob_put(session, mime, data_b64)
            }
            TermMsg::FeedBlobUploaded { session, result } => {
                match result {
                    Ok(blob) => {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            t.uploaded_blobs.push(blob);
                        }
                    }
                    Err(e) => self.push_event(&format!("error: blob upload: {e}"), Some(session)),
                }
                Task::none()
            }
            TermMsg::FeedPermissionSelect {
                session,
                request_id,
                option_id,
            } => {
                let d = Daemon::for_node(&session.node);
                let id = session.id.clone();
                let rid = request_id.clone();
                let decision = protoagent_protocol::PermissionDecision::SelectOption { option_id };
                perform(
                    move || d.with_conn(|c| c.session_permission(&id, &rid, decision)),
                    move |r| {
                        Msg::Term(TermMsg::FeedAnswered(
                            session,
                            request_id,
                            r.map_err(|e| format!("{e:#}")),
                        ))
                    },
                )
            }
            TermMsg::FeedElicitationDraft(session, request_id, value) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.elicitation_drafts.insert(request_id, value);
                }
                Task::none()
            }
            TermMsg::FeedElicitationReply {
                session,
                request_id,
                action,
                content,
            } => {
                let resolved_content = if action == "accept" {
                    content.or_else(|| {
                        self.ws.terms.get(&session).and_then(|t| {
                            t.elicitation_drafts
                                .get(&request_id)
                                .filter(|s| !s.is_empty())
                                .map(|v| serde_json::json!({ "value": v }))
                        })
                    })
                } else {
                    None
                };
                let req = protoagent_protocol::SessionControl::ElicitationReply {
                    request_id: request_id.clone(),
                    action,
                    content: resolved_content,
                };
                let rid = request_id;
                control(session, req, move |s, r| {
                    TermMsg::FeedElicitationReplied(s, rid, r)
                })
            }
            TermMsg::FeedElicitationReplied(session, request_id, res) => {
                match res {
                    Ok(_) => {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            let prefix = format!("{request_id}\0");
                            t.elicitation_drafts
                                .retain(|k, _| k != &request_id && !k.starts_with(&prefix));
                            let s = t.shared.lock().unwrap();
                            let mut f = s.feed.lock().unwrap();
                            f.mark_elicitation_resolved(&request_id);
                        }
                    }
                    Err(e) => {
                        self.push_event(&format!("error: elicitation reply: {e}"), Some(session));
                    }
                }
                Task::none()
            }
            TermMsg::FeedAuthenticate { session, method_id } => {
                let req = protoagent_protocol::SessionControl::Authenticate { method_id };
                control(session, req, TermMsg::FeedAuthReplied)
            }
            TermMsg::FeedAuthReplied(session, res) => {
                // Only clear `AuthRequired` when the driver emits `auth_resolved` after a
                // successful `authenticate` JSON-RPC reply (never optimistically on "queued").
                if let Err(e) = res {
                    self.push_event(&format!("error: authenticate: {e}"), Some(session));
                }
                Task::none()
            }
            TermMsg::FeedPromptSent(session, res) => {
                let failed = if let Err(e) = res {
                    self.push_event(&format!("error: prompt: {e}"), Some(session.clone()));
                    true
                } else {
                    false
                };
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if let Some(sent) = t.in_flight_prompt.take() {
                        if failed {
                            t.queued.retain(|q| q.id != sent.queued_id);
                            if t.draft.is_empty() {
                                t.set_draft(&sent.draft);
                            }
                            if t.attachments.is_empty() {
                                t.attachments = sent.attachments;
                            }
                            t.uploaded_blobs.extend(sent.uploaded);
                        }
                    }
                    if let Some(next) = t.pending_prompts.pop_front() {
                        t.prompt_in_flight = true;
                        t.in_flight_prompt = Some(next.clone());
                        return dispatch_acp_prompt(session, next);
                    }
                    t.prompt_in_flight = false;
                }
                Task::none()
            }
            TermMsg::FeedExtCommand {
                session,
                namespace,
                kind,
                payload,
            } => {
                let raw = match serde_json::value::RawValue::from_string(payload) {
                    Ok(r) => r,
                    Err(e) => {
                        self.push_event(&format!("error: ext command payload: {e}"), Some(session));
                        return Task::none();
                    }
                };
                if matches!(namespace.as_str(), "_auggie" | "auggie") && kind == "enhancePrompt" {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw.get()) {
                        if val.get("action").and_then(serde_json::Value::as_str) == Some("apply") {
                            if let Some(prompt) = val
                                .get("enhancedPrompt")
                                .and_then(serde_json::Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                if let Some(t) = self.ws.terms.get_mut(&session) {
                                    t.set_draft(prompt);
                                }
                            }
                        }
                    }
                }
                let req = protoagent_protocol::SessionControl::ExtCommand {
                    namespace,
                    kind,
                    payload: raw,
                };
                control(session, req, TermMsg::FeedControlled)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_slice_deduplicates_and_decodes_split_multibyte_utf8() {
        use base64::Engine;
        let full = "hi € 😀 end".as_bytes();
        // Split right inside the 3-byte euro (€ = E2 82 AC) and 4-byte emoji (😀 = F0 9F 98 80).
        let s1 = &full[..5];
        let s2 = &full[5..10];
        let s3 = &full[10..];
        let mut entry = crate::workspace::ExpandedBlob {
            text: String::new(),
            next_offset: 0,
            total_bytes: full.len() as u64,
            eof: false,
            pending_offset: None,
            utf8_tail: Vec::new(),
        };
        let mk = |bytes: &[u8], eof: bool| {
            serde_json::json!({
                "data_b64": base64::engine::general_purpose::STANDARD.encode(bytes),
                "total_bytes": full.len() as u64,
                "eof": eof,
            })
        };
        apply_blob_slice(&mut entry, 0, &mk(s1, false));
        // Duplicate offset 0 must be ignored.
        apply_blob_slice(&mut entry, 0, &mk(s1, false));
        apply_blob_slice(&mut entry, s1.len() as u64, &mk(s2, false));
        apply_blob_slice(&mut entry, (s1.len() + s2.len()) as u64, &mk(s3, true));
        assert_eq!(entry.text, "hi € 😀 end");
        assert!(entry.eof);
        assert!(entry.utf8_tail.is_empty());
        assert_eq!(entry.next_offset, full.len() as u64);
    }
}
