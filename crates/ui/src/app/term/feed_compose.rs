//! The feed composer: the draft and its editor, `/` and `@` completion, attachments,
//! prompt history and sending.

use super::*;

impl App {
    pub(in crate::app) fn handle_feed_compose(&mut self, msg: TermMsg) -> Task<Msg> {
        match msg {
            TermMsg::FeedDraft(session, s) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.set_draft(&s);
                }
                Task::none()
            }
            TermMsg::FeedEditorAction(session, action) => {
                let mut tasks = Vec::new();
                let (want_models, want_files, project_path) = {
                    let Some(t) = self.ws.terms.get_mut(&session) else {
                        return Task::none();
                    };
                    let prev = t.draft.clone();
                    t.draft_editor.perform(action);
                    let cur = t.draft_editor.text();
                    if cur != prev {
                        t.draft = cur;
                        t.complete_idx = 0;
                        t.complete_dismissed = None;
                    }
                    let q = crate::views::prompt::active_query(&t.draft_editor);
                    let wm = matches!(q, Some(crate::views::prompt::Query::Slash { .. }))
                        && t.models.is_empty()
                        && t.commands.is_empty();
                    let wf = matches!(q, Some(crate::views::prompt::Query::File { .. }))
                        && !t.files_loaded;
                    if wf {
                        t.files_loaded = true;
                    }
                    (wm, wf, t.project.path.clone())
                };
                if want_models {
                    tasks.push(self.handle_term(TermMsg::FeedModels(session.clone())));
                }
                if want_files {
                    if session.node.is_local() {
                        tasks.push(load_project_files(session.clone(), project_path));
                    } else {
                        let req = protoagent_protocol::SessionControl::FileSuggestions {
                            query: String::new(),
                        };
                        let p = project_path.clone();
                        tasks.push(control(session.clone(), req, move |s, r| {
                            TermMsg::FeedRemoteFilesLoaded(s, p, r)
                        }));
                    }
                }
                if self.ws.focused_key() == Some(&session) {
                    tasks.push(iced::widget::operation::focus(
                        crate::views::feed::composer::feed_composer_id(&session),
                    ));
                }
                Task::batch(tasks)
            }
            TermMsg::FeedCompleteMove(session, delta) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    let count = crate::views::feed::composer::candidate_count(t);
                    if count > 0 {
                        t.complete_idx = crate::views::prompt::step(t.complete_idx, count, delta);
                    }
                }
                Task::none()
            }
            TermMsg::FeedCompletePick(session, replacement) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    crate::views::feed::composer::apply_completion(t, &replacement);
                }
                if self.ws.focused_key() == Some(&session) {
                    iced::widget::operation::focus(crate::views::feed::composer::feed_composer_id(
                        &session,
                    ))
                } else {
                    Task::none()
                }
            }
            TermMsg::FeedCompleteDismiss(session) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.complete_dismissed =
                        crate::views::prompt::active_query(&t.draft_editor).map(|q| q.raw_key());
                }
                Task::none()
            }
            TermMsg::FeedInsertPrefix(session, ch) => {
                let mut tasks = Vec::new();
                let (want_models, want_files, project_path) = {
                    let Some(t) = self.ws.terms.get_mut(&session) else {
                        return Task::none();
                    };
                    let mut text = t.draft_editor.text();
                    if matches!(ch, '/' | '@')
                        && !text.is_empty()
                        && !text.ends_with('\n')
                        && !text.ends_with(' ')
                    {
                        text.push(' ');
                    }
                    text.push(ch);
                    t.set_draft(&text);
                    t.complete_idx = 0;
                    t.complete_dismissed = None;
                    let wm = ch == '/' && t.models.is_empty() && t.commands.is_empty();
                    let wf = ch == '@' && !t.files_loaded;
                    if wf {
                        t.files_loaded = true;
                    }
                    (wm, wf, t.project.path.clone())
                };
                if want_models {
                    tasks.push(self.handle_term(TermMsg::FeedModels(session.clone())));
                }
                if want_files {
                    if session.node.is_local() {
                        tasks.push(load_project_files(session.clone(), project_path));
                    } else {
                        let req = protoagent_protocol::SessionControl::FileSuggestions {
                            query: String::new(),
                        };
                        let p = project_path.clone();
                        tasks.push(control(session.clone(), req, move |s, r| {
                            TermMsg::FeedRemoteFilesLoaded(s, p, r)
                        }));
                    }
                }
                if self.ws.focused_key() == Some(&session) {
                    tasks.push(iced::widget::operation::focus(
                        crate::views::feed::composer::feed_composer_id(&session),
                    ));
                }
                Task::batch(tasks)
            }
            TermMsg::FeedFilesLoaded(session, files) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.files = files;
                }
                Task::none()
            }
            TermMsg::FeedRemoteFilesLoaded(session, project_path, res) => {
                let files = res
                    .ok()
                    .map(|v| extract_file_suggestions(&v))
                    .unwrap_or_default();
                if !files.is_empty() {
                    if let Some(t) = self.ws.terms.get_mut(&session) {
                        t.files = files;
                    }
                    return Task::none();
                }
                // Older remote daemons or CLIs without `file_suggestions`: fall back silently to `list_files`.
                load_remote_files_fallback(session, project_path)
            }
            TermMsg::FeedCopy(text) => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(text);
                }
                Task::none()
            }
            TermMsg::FeedCopyToolDiff(session, id) => {
                // Release `feed.lock()` before running `tool_diff_copy_text`, and reuse cached
                // `PrecomputedDiff` lines directly when available (zero LCS).
                enum CopySource {
                    Precomputed(std::sync::Arc<protoagent_ui_lib::components::PrecomputedDiff>),
                    Raw(
                        protoagent_core::feed::ToolKind,
                        String,
                        serde_json::Value,
                        Vec<protoagent_core::feed::PatchHunk>,
                    ),
                }
                let src = self.run_feed_pane(&session).and_then(|t| {
                    let feed = std::sync::Arc::clone(&t.shared.lock().unwrap().feed);
                    let f = feed.lock().unwrap();
                    let (idx, item) =
                        f.feed().items.iter().enumerate().rev().find(|(_, item)| {
                            matches!(
                                item,
                                protoagent_core::feed::Item::Tool { id: tid, .. } if tid == &id
                            )
                        })?;
                    let protoagent_core::feed::Item::Tool {
                        name,
                        kind,
                        input,
                        result,
                        patch,
                        ..
                    } = item
                    else {
                        return None;
                    };
                    if let Some(entry) = f.diffs.get(&idx) {
                        if entry.patch_len == patch.len()
                            && entry.has_result == result.is_some()
                            && !entry.diff.is_empty()
                        {
                            return Some(CopySource::Precomputed(std::sync::Arc::clone(
                                &entry.diff,
                            )));
                        }
                    }
                    Some(CopySource::Raw(
                        *kind,
                        name.clone(),
                        input.clone(),
                        patch.clone(),
                    ))
                });
                let text = src.and_then(|s| {
                    let formatted = match s {
                        CopySource::Precomputed(pre) => {
                            let mut out = String::new();
                            for p in &pre.lines {
                                if p.line.sign == '@' {
                                    continue;
                                }
                                if !out.is_empty() {
                                    out.push('\n');
                                }
                                out.push(p.line.sign);
                                out.push_str(&p.line.text);
                            }
                            out
                        }
                        CopySource::Raw(kind, name, input, patch) => {
                            crate::views::feed::tool_diff_copy_text(kind, &name, &input, &patch)
                        }
                    };
                    (!formatted.is_empty()).then_some(formatted)
                });
                if let Some(text) = text {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(text);
                    }
                }
                Task::none()
            }
            TermMsg::FeedAttachmentReady {
                session,
                upload_id,
                result,
            } => {
                let Some(t) = self.ws.terms.get_mut(&session) else {
                    if let (
                        true,
                        Ok(crate::workspace::AttachedFile {
                            payload: crate::workspace::AttachmentPayload::NodePath(path),
                            ..
                        }),
                    ) = (session.node.is_local(), result)
                    {
                        return perform(
                            move || {
                                let _ = std::fs::remove_file(path);
                            },
                            |_| Msg::Noop,
                        );
                    }
                    return Task::none();
                };
                t.uploading.retain(|u| u.id != upload_id);
                match result {
                    Ok(att) => {
                        let notice = format_upload_notice(&[(att.label.clone(), att.size_bytes)]);
                        t.attachments.push(att);
                        self.push_event(&notice, Some(session.clone()));
                        if self.ws.focused_key() == Some(&session) {
                            return iced::widget::operation::focus(
                                crate::views::feed::composer::feed_composer_id(&session),
                            );
                        }
                    }
                    Err(e) => self.push_event(&format!("upload failed: {e}"), Some(session)),
                }
                Task::none()
            }
            TermMsg::FeedRemoveAttachment(session, idx) => {
                let removed =
                    self.ws.terms.get_mut(&session).and_then(|t| {
                        (idx < t.attachments.len()).then(|| t.attachments.remove(idx))
                    });
                if let (
                    true,
                    Some(crate::workspace::AttachedFile {
                        payload: crate::workspace::AttachmentPayload::NodePath(path),
                        ..
                    }),
                ) = (session.node.is_local(), removed)
                {
                    return perform(
                        move || {
                            let _ = std::fs::remove_file(path);
                        },
                        |_| Msg::Noop,
                    );
                }
                Task::none()
            }
            TermMsg::FeedHistory(session, delta) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if t.history.is_empty() {
                        return Task::none();
                    }
                    let next = match (t.history_idx, delta < 0) {
                        (None, true) => Some(t.history.len() - 1),
                        (None, false) => None,
                        (Some(i), true) => Some(i.saturating_sub(1)),
                        (Some(i), false) if i + 1 < t.history.len() => Some(i + 1),
                        (Some(_), false) => None,
                    };
                    t.history_idx = next;
                    match next {
                        Some(i) => {
                            let h = t.history[i].clone();
                            t.set_draft(&h);
                        }
                        None => t.set_draft(""),
                    }
                }
                Task::none()
            }
            TermMsg::FeedSend(session) => {
                // Route by the profile's declared transport (not `feed.capabilities`, which is
                // absent before `Init` or after tail truncation).
                let (kind, profile_is_acp) = self
                    .find(&session)
                    .map(|(p, a)| {
                        let k = p.resolved_kind(a);
                        let prof_acp = protoagent_core::profiles::Profile::builtin(&a.agent)
                            .and_then(|prof| prof.acp)
                            .is_some_and(|c| {
                                c.transport
                                    != protoagent_protocol::agent::HeadlessTransport::StreamJson
                            })
                            || k.config_client_name() == "acp";
                        (k, prof_acp)
                    })
                    .unwrap_or((protoagent_core::agent::AgentKind::Claude, false));
                let Some(t) = self.ws.terms.get_mut(&session) else {
                    return Task::none();
                };
                let (feed_has_caps, feed_caps_supports_images) = {
                    let s = t.shared.lock().unwrap();
                    let f = s.feed.lock().unwrap();
                    (
                        f.feed().capabilities.is_some(),
                        f.feed().capabilities.as_ref().map(|c| c.supports_images),
                    )
                };
                let is_acp = profile_is_acp || feed_has_caps;
                let has_inline_img = t.attachments.iter().any(|att| {
                    matches!(
                        att.payload,
                        crate::workspace::AttachmentPayload::Inline { .. }
                    )
                });
                // Check capability BEFORE taking draft/attachments or pushing a queued bubble.
                if is_acp && has_inline_img && feed_caps_supports_images == Some(false) {
                    self.push_event(
                        "error: agent does not support image attachments",
                        Some(session),
                    );
                    return Task::none();
                }
                let saved_attachments = t.attachments.clone();
                let text = t.take_draft();
                let attachments = std::mem::take(&mut t.attachments);
                t.history_idx = None;
                let total_count = attachments.len();
                let first_meta = attachments.first().map(|a| (a.label.clone(), a.size_bytes));
                let mut inline_imgs: Vec<(String, String)> = Vec::new();
                let mut node_lines: Vec<String> = Vec::new();
                for att in attachments {
                    match att.payload {
                        crate::workspace::AttachmentPayload::Inline { media_type, base64 } => {
                            inline_imgs.push((media_type, base64));
                        }
                        crate::workspace::AttachmentPayload::NodePath(path) => {
                            node_lines.push(protoagent_core::feed::format_attached_line(
                                &path,
                                &att.label,
                                att.size_bytes,
                                att.is_image,
                            ));
                        }
                    }
                }
                let send_text = compose_text_with_lines(&text, &node_lines);
                if !send_text.trim().is_empty() || !inline_imgs.is_empty() {
                    if !text.trim().is_empty()
                        && t.history.last().map(String::as_str) != Some(text.as_str())
                    {
                        t.history.push(text.clone());
                    }
                    let feed = std::sync::Arc::clone(&t.shared.lock().unwrap().feed);
                    let f = feed.lock().unwrap();
                    let start =
                        crate::views::feed::pending_queued_start(&f.feed().items, &t.queued);
                    t.queued.drain(..start);
                    let queued_label = if !text.trim().is_empty() {
                        text.clone()
                    } else if let (1, Some((label, size_bytes))) = (total_count, first_meta) {
                        format!(
                            "[{label} · {}]",
                            protoagent_core::feed::format_byte_size(size_bytes)
                        )
                    } else {
                        format!("[{total_count} files]")
                    };
                    t.next_queued_id += 1;
                    let queued_id = t.next_queued_id;
                    t.queued.push(crate::workspace::QueuedMessage {
                        id: queued_id,
                        text: queued_label,
                        at: f.feed().items.len(),
                    });
                    drop(f);
                    if is_acp {
                        let uploaded = std::mem::take(&mut t.uploaded_blobs);
                        let legacy_fallback = inline_imgs
                            .is_empty()
                            .then(|| kind.headless_user_message(&send_text));
                        let pending = crate::workspace::PendingPrompt {
                            text: send_text,
                            draft: text,
                            attachments: saved_attachments,
                            inline_imgs,
                            uploaded,
                            legacy_fallback,
                            queued_id,
                        };
                        if t.prompt_in_flight {
                            t.pending_prompts.push_back(pending);
                            return Task::none();
                        }
                        t.prompt_in_flight = true;
                        t.in_flight_prompt = Some(pending.clone());
                        return super::feed_control::dispatch_acp_prompt(session, pending);
                    }
                    let line = kind.headless_user_message_with_images(&send_text, &inline_imgs);
                    term_cmd(&session, TermCmd::Send(line.into_bytes()));
                }
                Task::none()
            }
            TermMsg::FeedDismissQueued(session, id) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.queued.retain(|m| m.id != id);
                }
                Task::none()
            }
            _ => unreachable!("routed by handle_term"),
        }
    }
}

/// Prepends formatted `[Attached ...]` descriptor lines to the user's draft text for agents
/// whose `stream-json` stdin only accepts text blocks.
pub(in crate::app) fn compose_text_with_lines(text: &str, lines: &[String]) -> String {
    if lines.is_empty() {
        text.to_string()
    } else if text.trim().is_empty() {
        lines.join("\n")
    } else {
        format!("{}\n{text}", lines.join("\n"))
    }
}
