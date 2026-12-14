//! Terminal messages: daemon output, widget events, keyboard input, cursor blink.

use crate::*;

/// Terminal messages, `Msg::Term`; worker and widget events carry the session id.
#[derive(Debug, Clone)]
pub enum TermMsg {
    /// a program in the terminal wrote the clipboard (OSC 52), live output only
    Clipboard(String),
    /// воркер дописал вывод в TermShared — перерисовка
    Output(SessionKey),
    TailEnd(SessionKey),
    Conn(SessionKey, Conn),
    Widget(SessionKey, TermWidgetMsg),
    Key(Vec<u8>),
    Paste,
    /// Ctrl+V in a remote session: the clipboard image as a file on the node, else ^V
    CtrlV,
    /// a clipboard image saved where the session's agent can read it: its path, or why not
    PastePath(SessionKey, Result<String, String>),
    /// a file dropped on the window: its path goes into the focused session as typed text
    FileDropped(std::path::PathBuf),
    Copy,
    /// второй шаг отправки из редактора: Enter отдельной записью
    SendRaw(SessionKey, Vec<u8>),
    /// the feed's input line changed
    FeedDraft(SessionKey, String),
    /// an action on the feed's multiline composer editor
    FeedEditorAction(SessionKey, iced::widget::text_editor::Action),
    /// move selection in the `/` or `@` completion popup (`-1` up, `+1` down)
    FeedCompleteMove(SessionKey, i32),
    /// accept a completion item (replaces the active `/prefix` or `@prefix` token)
    FeedCompletePick(SessionKey, String),
    /// dismiss the active completion popup until the query changes
    FeedCompleteDismiss(SessionKey),
    /// insert `/` or `@` from the composer toolbar buttons
    FeedInsertPrefix(SessionKey, char),
    /// project file list loaded for `@file` completion
    FeedFilesLoaded(SessionKey, Vec<String>),
    /// remote `@file` suggestions returned by `file_suggestions` control request (falls back to `list_files`)
    FeedRemoteFilesLoaded(SessionKey, String, Result<serde_json::Value, String>),
    /// set reasoning effort level (`low` / `medium` / `high` / `max`) via `apply_flag_settings`
    FeedSetEffort(SessionKey, String),
    /// reply to `apply_flag_settings` for effort level
    FeedEffortSet(SessionKey, String, Result<serde_json::Value, String>),
    /// copy code block or diff text to clipboard
    FeedCopy(String),
    /// remove an attached clipboard image from the composer by index
    FeedRemoveAttachment(SessionKey, usize),
    /// step through previously sent prompts (`-1` older, `+1` newer)
    FeedHistory(SessionKey, i32),
    /// cycle permission mode (`Shift+Tab`: default → acceptEdits → plan [→ auto])
    FeedCycleMode(SessionKey),
    /// the feed's input line goes to the agent as its next message
    FeedSend(SessionKey),
    /// a permission question answered from the feed: request id, the CLI's answer object
    FeedAnswer(SessionKey, String, protoagent_core::feed::Answer),
    /// deny a question with the message line's text as what Claude should do instead
    FeedDenyWith(SessionKey, String),
    /// an AskUserQuestion option clicked: request id, question, label, whether several may be
    /// picked (a click then toggles it; otherwise it replaces the pick)
    FeedPick(SessionKey, String, String, String, bool),
    /// the daemon took the answer, or why not (the buttons come back)
    FeedAnswered(SessionKey, String, Result<(), String>),
    /// Stop in the feed: the headless agent's current turn ends, the session stays
    FeedStop(SessionKey),
    /// the daemon took the stop, or why not
    FeedStopped(SessionKey, Result<(), String>),
    /// stop a running background subagent task via `stop_task` control request
    FeedStopTask(SessionKey, String),
    /// reply to `stop_task`
    FeedTaskStopped(SessionKey, String, Result<serde_json::Value, String>),
    /// toggle the MCP server status popover above the composer and refresh via `mcp_status`
    FeedMcpToggle(SessionKey),
    /// live MCP server statuses returned by `mcp_status`
    FeedMcpLoaded(SessionKey, Result<serde_json::Value, String>),
    /// the feed's model picker opened: its models are asked once (`initialize`)
    FeedModels(SessionKey),
    FeedModelsLoaded(SessionKey, Result<serde_json::Value, String>),
    /// a control request from the feed's header (`set_model`, `set_permission_mode`)
    FeedControl(SessionKey, serde_json::Value),
    /// its reply: the model or mode the CLI took, or why not
    FeedControlled(SessionKey, Result<serde_json::Value, String>),
    /// a question's proposed text opened for editing (its text) or the edit dropped (None)
    FeedEdit(SessionKey, String, Option<String>),
    FeedEditAction(SessionKey, String, iced::widget::text_editor::Action),
    /// undo the files changed since a user message (its uuid): a dry run first (`true`),
    /// then the restore once confirmed
    FeedRewind(SessionKey, String, bool),
    FeedRewound(SessionKey, String, bool, Result<serde_json::Value, String>),
    FeedRewindCancel(SessionKey),
    /// a tool call in the feed opened or closed: its tool use id
    FeedFold(SessionKey, String),
    /// toggle Unified vs Split view on a diff card, by tool use id
    FeedSplitDiff(SessionKey, String),
    /// open (`Some(text)`) or close (`None`) a read-only selectable text view for a feed block
    FeedSelectToggle(SessionKey, String, Option<String>),
    /// cursor/selection/scroll action inside a read-only selectable feed block (edits ignored)
    FeedSelectAction(SessionKey, String, iced::widget::text_editor::Action),
}

impl TermMsg {
    /// The session the user typed or answered into: a feed's draft, send, answer, pick or
    /// edit. Keys and pastes go to the focused pane (`handle_term`).
    fn feed_input(&self) -> Option<&SessionKey> {
        match self {
            TermMsg::FeedDraft(s, _)
            | TermMsg::FeedEditorAction(s, _)
            | TermMsg::FeedCompletePick(s, _)
            | TermMsg::FeedInsertPrefix(s, _)
            | TermMsg::FeedSend(s)
            | TermMsg::FeedAnswer(s, ..)
            | TermMsg::FeedDenyWith(s, _)
            | TermMsg::FeedPick(s, ..)
            | TermMsg::FeedEdit(s, ..)
            | TermMsg::FeedEditAction(s, ..) => Some(s),
            _ => None,
        }
    }
}

impl App {
    pub(crate) fn handle_term(&mut self, msg: TermMsg) -> Task<Msg> {
        // a feed pane's stdin takes NDJSON lines only: raw keys, pastes and drops would
        // prefix the next message and the CLI rejects the line
        let raw_to = match &msg {
            TermMsg::Key(_) | TermMsg::Paste | TermMsg::CtrlV | TermMsg::FileDropped(_) => {
                self.ws.focused_key().cloned()
            }
            TermMsg::PastePath(s, _) => Some(s.clone()),
            _ => None,
        };
        // any input into a pane keeps its preview tab (VS Code: editing pins)
        if let Some(k) = raw_to.clone().or_else(|| msg.feed_input().cloned()) {
            self.ws.pin(&k);
        }
        if let Some(k) = raw_to.filter(|k| self.shows_feed(k)) {
            match msg {
                TermMsg::Paste | TermMsg::CtrlV => {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        if let Ok(text) = cb.get_text() {
                            if let Some(t) = self.ws.terms.get_mut(&k) {
                                t.draft_editor
                                    .perform(iced::widget::text_editor::Action::Edit(
                                        iced::widget::text_editor::Edit::Paste(
                                            std::sync::Arc::new(text),
                                        ),
                                    ));
                                t.draft = t.draft_editor.text();
                            }
                        } else if let Ok(img) = cb.get_image() {
                            if let (Some(t), Ok(att)) =
                                (self.ws.terms.get_mut(&k), encode_clipboard_png(&img))
                            {
                                t.attachments.push(att);
                            }
                        }
                    }
                }
                TermMsg::FileDropped(path) => {
                    if let Some(t) = self.ws.terms.get_mut(&k) {
                        let rel = path
                            .strip_prefix(&t.project.path)
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
                        let mut text = t.draft_editor.text();
                        if !text.is_empty() && !text.ends_with(' ') && !text.ends_with('\n') {
                            text.push(' ');
                        }
                        text.push('@');
                        text.push_str(&rel);
                        text.push(' ');
                        t.set_draft(&text);
                    }
                }
                _ => {}
            }
            return Task::none();
        }
        match msg {
            TermMsg::Output(_) => Task::none(),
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
                    let q = crate::views::feed::composer::active_query(&t.draft_editor);
                    let wm = matches!(q, Some(crate::views::feed::composer::Query::Slash { .. }))
                        && t.models.is_empty()
                        && t.commands.is_empty();
                    let wf = matches!(q, Some(crate::views::feed::composer::Query::File { .. }))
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
                        tasks.push(load_project_files(session, project_path));
                    } else {
                        let req = serde_json::json!({"subtype": "file_suggestions", "query": ""});
                        let p = project_path.clone();
                        tasks.push(control(session, req, move |s, r| {
                            TermMsg::FeedRemoteFilesLoaded(s, p, r)
                        }));
                    }
                }
                Task::batch(tasks)
            }
            TermMsg::FeedCompleteMove(session, delta) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    let count = crate::views::feed::composer::candidate_count(t);
                    if count > 0 {
                        let cur = t.complete_idx.min(count - 1) as isize;
                        let next = (cur + delta as isize).rem_euclid(count as isize) as usize;
                        t.complete_idx = next;
                    }
                }
                Task::none()
            }
            TermMsg::FeedCompletePick(session, replacement) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    crate::views::feed::composer::apply_completion(t, &replacement);
                }
                Task::none()
            }
            TermMsg::FeedCompleteDismiss(session) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.complete_dismissed =
                        crate::views::feed::composer::active_query(&t.draft_editor)
                            .map(|q| q.raw_key());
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
                        tasks.push(load_project_files(session, project_path));
                    } else {
                        let req = serde_json::json!({"subtype": "file_suggestions", "query": ""});
                        let p = project_path.clone();
                        tasks.push(control(session, req, move |s, r| {
                            TermMsg::FeedRemoteFilesLoaded(s, p, r)
                        }));
                    }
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
            TermMsg::FeedSetEffort(session, level) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.effort = Some(level.clone());
                }
                let req = serde_json::json!({
                    "subtype": "apply_flag_settings",
                    "settings": { "effortLevel": level },
                });
                let lvl = level;
                control(session, req, move |s, r| TermMsg::FeedEffortSet(s, lvl, r))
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
            TermMsg::FeedCopy(text) => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(text);
                }
                Task::none()
            }
            TermMsg::FeedRemoveAttachment(session, idx) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if idx < t.attachments.len() {
                        t.attachments.remove(idx);
                    }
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
            TermMsg::FeedSend(session) => {
                // each agent reads its own message line (`AgentKind::headless_user_message`)
                let kind = self
                    .find(&session)
                    .map_or(protoagent_core::agent::AgentKind::Claude, |(_, a)| {
                        protoagent_core::agent::AgentKind::from_name(&a.agent)
                    });
                let Some(t) = self.ws.terms.get_mut(&session) else {
                    return Task::none();
                };
                let text = t.take_draft();
                let attachments = std::mem::take(&mut t.attachments);
                t.history_idx = None;
                if !text.trim().is_empty() || !attachments.is_empty() {
                    if !text.trim().is_empty()
                        && t.history.last().map(String::as_str) != Some(text.as_str())
                    {
                        t.history.push(text.clone());
                    }
                    let feed = std::sync::Arc::clone(&t.shared.lock().unwrap().feed);
                    let f = feed.lock().unwrap();
                    t.queued
                        .retain(|(q, at)| !crate::views::feed::echoed(&f.feed().items, q, *at));
                    let queued_label = if text.trim().is_empty() {
                        format!("[{} image(s)]", attachments.len())
                    } else {
                        text.clone()
                    };
                    t.queued.push((queued_label, f.feed().items.len()));
                    drop(f);
                    let imgs: Vec<(String, String)> = attachments
                        .into_iter()
                        .map(|a| (a.media_type, a.base64))
                        .collect();
                    let line = kind.headless_user_message_with_images(&text, &imgs);
                    term_cmd(&session, TermCmd::Send(line.into_bytes()));
                }
                Task::none()
            }
            TermMsg::FeedStop(session) => {
                match self.ws.terms.get_mut(&session) {
                    Some(t) if !t.stopping => t.stopping = true,
                    _ => return Task::none(),
                }
                let use_control = self.find(&session).is_some_and(|(_, a)| {
                    protoagent_core::agent::AgentKind::from_name(&a.agent)
                        .caps()
                        .control_requests
                });
                let d = Daemon::for_node(&session.node);
                let id = session.id.clone();
                perform(
                    move || {
                        d.with_conn(|c| {
                            if use_control {
                                c.interrupt(&id)
                            } else {
                                // Agy does not support `control_request` interrupt; send SIGINT.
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
                if !self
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
            TermMsg::FeedEdit(session, request_id, text) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    match text {
                        Some(s) => {
                            let c = iced::widget::text_editor::Content::with_text(&s);
                            t.editing.insert(request_id, c);
                        }
                        None => {
                            t.editing.remove(&request_id);
                        }
                    }
                }
                Task::none()
            }
            TermMsg::FeedEditAction(session, request_id, action) => {
                let c =
                    (self.ws.terms.get_mut(&session)).and_then(|t| t.editing.get_mut(&request_id));
                if let Some(c) = c {
                    c.perform(action);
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
            TermMsg::FeedFold(session, id) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if !t.toggled.remove(&id) {
                        t.toggled.insert(id);
                    }
                }
                Task::none()
            }
            TermMsg::FeedSplitDiff(session, id) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if !t.split_diffs.remove(&id) {
                        t.split_diffs.insert(id);
                    }
                }
                Task::none()
            }
            TermMsg::FeedSelectToggle(session, id, text) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    match text {
                        Some(s) => {
                            t.selecting
                                .insert(id, iced::widget::text_editor::Content::with_text(&s));
                        }
                        None => {
                            t.selecting.remove(&id);
                        }
                    }
                }
                Task::none()
            }
            TermMsg::FeedSelectAction(session, id, action) => {
                if !matches!(action, iced::widget::text_editor::Action::Edit(_)) {
                    if let Some(c) = self
                        .ws
                        .terms
                        .get_mut(&session)
                        .and_then(|t| t.selecting.get_mut(&id))
                    {
                        c.perform(action);
                    }
                }
                Task::none()
            }
            TermMsg::FeedAnswered(session, request_id, r) => {
                if let Err(e) = r {
                    if let Some(t) = self.ws.terms.get_mut(&session) {
                        t.answered.remove(&request_id);
                    }
                    self.push_event(&format!("error: answer: {e}"), Some(session));
                }
                Task::none()
            }
            TermMsg::FeedPick(session, request_id, question, label, multi) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    let chosen = t
                        .picks
                        .entry(request_id)
                        .or_default()
                        .entry(question)
                        .or_default();
                    match chosen.iter().position(|l| *l == label) {
                        Some(i) if multi => {
                            chosen.remove(i);
                        }
                        Some(_) => {}
                        None if multi => chosen.push(label),
                        None => *chosen = vec![label],
                    }
                }
                Task::none()
            }
            TermMsg::FeedDenyWith(session, request_id) => {
                let Some(t) = self.ws.terms.get_mut(&session) else {
                    return Task::none();
                };
                let message = t.take_draft();
                let answer = protoagent_core::feed::Answer::deny(&message);
                self.handle_term(TermMsg::FeedAnswer(session, request_id, answer))
            }
            TermMsg::FeedAnswer(session, request_id, response) => {
                let fresh = (self.ws.terms.get_mut(&session)).is_some_and(|t| {
                    t.editing.remove(&request_id);
                    t.answered.insert(request_id.clone())
                });
                if !fresh {
                    return Task::none();
                }
                let d = Daemon::for_node(&session.node);
                let id = session.id.clone();
                perform(
                    {
                        let request_id = request_id.clone();
                        move || {
                            d.with_conn(|c| {
                                c.answer_permission(&id, &request_id, response.to_value())
                            })
                        }
                    },
                    move |r| {
                        let r = r.map_err(|e| format!("{e:#}"));
                        Msg::Term(TermMsg::FeedAnswered(session, request_id, r))
                    },
                )
            }
            TermMsg::TailEnd(session) => {
                let Some(t) = self.ws.terms.get(&session) else {
                    return Task::none();
                };
                let shared = std::sync::Arc::clone(&t.shared);
                let size = move || shared.lock().unwrap().want();
                let (id, d) = (t.session.id.clone(), Daemon::for_node(&t.session.node));
                // SIGWINCH ping-pong: TUI перерисовывается под текущий размер
                perform(
                    move || {
                        let _ = d.with_conn(|conn| {
                            let (c, r) = size();
                            conn.resize(&id, c, r.saturating_sub(1))?;
                            std::thread::sleep(std::time::Duration::from_millis(120));
                            // re-read: a fit during the sleep would otherwise be overwritten by a stale size
                            let (c, r) = size();
                            conn.resize(&id, c, r)
                        });
                    },
                    |_| Msg::Noop,
                )
            }
            TermMsg::Widget(session, m) => self.on_term_widget(session, m),
            TermMsg::Conn(session, c) => {
                let mut auto_init = false;
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if let Conn::Exited { status, code } = &c {
                        let text = format!("session {status} (code {code})");
                        t.conn = c.clone();
                        self.push_event(&text, Some(session));
                        return Task::none();
                    }
                    if matches!(c, Conn::Connected) && !t.init_requested {
                        auto_init = true;
                    }
                    t.conn = c;
                }
                if auto_init && self.shows_feed(&session) {
                    // Pre-seed `/` commands from the project's `.claude/` snapshot so autocomplete
                    // works immediately before `initialize` replies.
                    if let Some(proj) = self.ws.terms.get(&session).map(|t| t.project.clone()) {
                        let pre: Vec<crate::workspace::SlashCmd> = self
                            .states
                            .get(&proj)
                            .map(|s| {
                                s.commands
                                    .iter()
                                    .filter(|c| c.kind != "agent")
                                    .map(|c| crate::workspace::SlashCmd {
                                        name: c.name.clone(),
                                        description: c.description.clone(),
                                        argument_hint: String::new(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !pre.is_empty() {
                            if let Some(t) = self.ws.terms.get_mut(&session) {
                                if t.commands.is_empty() {
                                    t.commands = pre;
                                }
                            }
                        }
                    }
                    let supports_ctrl = self.find(&session).is_some_and(|(_, a)| {
                        protoagent_core::agent::AgentKind::from_name(&a.agent)
                            .caps()
                            .control_requests
                    });
                    if supports_ctrl {
                        if let Some(t) = self.ws.terms.get_mut(&session) {
                            t.init_requested = true;
                        }
                        return self.handle_term(TermMsg::FeedModels(session));
                    }
                }
                Task::none()
            }
            TermMsg::Key(bytes) => {
                if let Some(t) = self.ws.focused() {
                    // ввод — к живому экрану, а не к прокрученной истории; выделение снимается
                    let mut s = t.shared.lock().unwrap();
                    s.scroll_to_bottom();
                    s.clear_selection();
                    drop(s);
                    term_cmd(&t.session, TermCmd::Input(bytes));
                }
                Task::none()
            }
            TermMsg::Paste => {
                let (Some(t), Ok(mut cb)) = (self.ws.focused(), arboard::Clipboard::new()) else {
                    return Task::none();
                };
                if let Ok(text) = cb.get_text() {
                    let bracketed = t.shared.lock().unwrap().bracketed_paste();
                    term_cmd(&t.session, TermCmd::Input(paste_bytes(&text, bracketed)));
                    return Task::none();
                }
                match cb.get_image() {
                    Ok(img) => paste_image(t.session.clone(), img),
                    Err(_) => Task::none(),
                }
            }
            TermMsg::CtrlV => {
                let Some(t) = self.ws.focused() else {
                    return Task::none();
                };
                match arboard::Clipboard::new().and_then(|mut c| c.get_image()) {
                    Ok(img) => paste_image(t.session.clone(), img),
                    Err(_) => Task::done(Msg::Term(TermMsg::Key(vec![0x16]))),
                }
            }
            TermMsg::PastePath(session, r) => {
                match (r, self.ws.terms.get(&session)) {
                    (Ok(path), Some(t)) => {
                        let bracketed = t.shared.lock().unwrap().bracketed_paste();
                        term_cmd(&session, TermCmd::Input(paste_bytes(&path, bracketed)));
                    }
                    (Ok(_), None) => {}
                    (Err(e), _) => self.push_event(&format!("image paste failed: {e}"), None),
                }
                Task::none()
            }
            TermMsg::FileDropped(path) => {
                let Some(t) = self.ws.focused() else {
                    return Task::none();
                };
                if !t.session.node.is_local() {
                    self.push_event("drop works for local sessions only", None);
                    return Task::none();
                }
                let bracketed = t.shared.lock().unwrap().bracketed_paste();
                // trailing space separates several dropped files
                let text = format!("{} ", quote_path(&path.display().to_string()));
                term_cmd(&t.session, TermCmd::Input(paste_bytes(&text, bracketed)));
                Task::none()
            }
            TermMsg::Copy => {
                let text = self
                    .ws
                    .focused()
                    .and_then(|t| t.shared.lock().unwrap().selection_text());
                match text {
                    Some(s) => {
                        let ok = super::window::set_clipboard(s);
                        self.push_event(
                            if ok {
                                "selection copied"
                            } else {
                                "clipboard unavailable"
                            },
                            None,
                        );
                    }
                    None => {
                        self.push_event("nothing selected — drag over the terminal to select", None)
                    }
                }
                Task::none()
            }
            TermMsg::Clipboard(text) => {
                if !super::window::set_clipboard(text) {
                    self.push_event("clipboard unavailable", None);
                }
                Task::none()
            }
            TermMsg::SendRaw(session, bytes) => {
                term_cmd(&session, TermCmd::Input(bytes));
                Task::none()
            }
        }
    }

    /// События виджета терминала (мышь, ссылки, фокус).
    pub(crate) fn on_term_widget(&mut self, session: SessionKey, m: TermWidgetMsg) -> Task<Msg> {
        match m {
            TermWidgetMsg::Focus => {
                if let Some((pane, i)) = self.ws.locate(&session) {
                    self.ws.activate(pane, i);
                }
                Task::none()
            }
            TermWidgetMsg::Input(bytes) => {
                term_cmd(&session, TermCmd::Input(bytes));
                Task::none()
            }
            TermWidgetMsg::OpenUrl(url) => {
                Task::done(Msg::Window(WindowMsg::open_on(&session.node, url)))
            }
            TermWidgetMsg::Changed => Task::none(),
            TermWidgetMsg::Selected(text) => {
                if !super::window::set_clipboard(text) {
                    self.push_event("clipboard unavailable", None);
                }
                Task::none()
            }
        }
    }
}

/// Saves a clipboard image as a PNG where the session's agent can read it (on its node),
/// then pastes the path: agents attach a pasted image path as the image.
/// Single-quotes a path that has a space or a quote, so the agent reads it as one path.
pub(crate) fn quote_path(p: &str) -> String {
    if p.contains([' ', '\'', '"']) {
        format!("'{}'", p.replace('\'', "'\\''"))
    } else {
        p.to_string()
    }
}

fn paste_image(session: SessionKey, img: arboard::ImageData<'static>) -> Task<Msg> {
    let node = session.node.clone();
    perform(
        move || save_png(&node, &img).map_err(|e| format!("{e:#}")),
        move |r| Msg::Term(TermMsg::PastePath(session, r)),
    )
}

fn save_png(node: &NodeId, img: &arboard::ImageData) -> anyhow::Result<String> {
    let mut data = Vec::new();
    let mut enc = png::Encoder::new(&mut data, img.width as u32, img.height as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(&img.bytes)?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let file = format!("paste-{millis}.png");
    if node.is_local() {
        let dir = std::env::temp_dir().join("protoagent-paste");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(file);
        std::fs::write(&path, data)?;
        return Ok(path.display().to_string());
    }
    let tunnel = crate::daemon::tunnel(node)
        .ok_or_else(|| anyhow::anyhow!("node {node} is not connected"))?;
    protoagent_core::client::nodes::upload(tunnel.host(), &file, &data)
}

/// A control request to a headless session's agent; its reply comes back as `done`.
fn control(
    session: SessionKey,
    request: serde_json::Value,
    done: impl FnOnce(SessionKey, Result<serde_json::Value, String>) -> TermMsg + Send + 'static,
) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    perform(
        move || d.with_conn(|c| c.control(&id, request)),
        move |r| Msg::Term(done(session, r.map_err(|e| format!("{e:#}")))),
    )
}

/// Lists up to 500 project-relative file paths for `@file` completion in the headless composer.
fn load_project_files(session: SessionKey, project_path: String) -> Task<Msg> {
    perform(
        move || list_files(&project_path),
        move |files| Msg::Term(TermMsg::FeedFilesLoaded(session, files)),
    )
}

fn list_files(root: &str) -> Vec<String> {
    const LIMIT: usize = 500;
    if let Ok(out) = std::process::Command::new("git")
        .args([
            "-C",
            root,
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut files: Vec<String> = s
                .lines()
                .filter(|l| !l.is_empty())
                .take(LIMIT)
                .map(str::to_string)
                .collect();
            files.sort();
            return files;
        }
    }
    let mut files = Vec::new();
    let base = std::path::Path::new(root);
    walk_dir(base, base, 0, LIMIT, &mut files);
    files.sort();
    files
}

fn walk_dir(
    root: &std::path::Path,
    dir: &std::path::Path,
    depth: usize,
    limit: usize,
    out: &mut Vec<String>,
) {
    if depth > 6 || out.len() >= limit {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if out.len() >= limit {
            break;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | "target" | "node_modules" | ".next" | "dist" | "build"
        ) {
            continue;
        }
        if path.is_dir() {
            walk_dir(root, &path, depth + 1, limit, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Encode an RGBA clipboard image as PNG + base64 for an Anthropic multimodal message block.
fn encode_clipboard_png(
    img: &arboard::ImageData,
) -> anyhow::Result<crate::workspace::AttachedImage> {
    let mut data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut data, img.width as u32, img.height as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&img.bytes)?;
    }
    let size_kb = data.len().div_ceil(1024);
    Ok(crate::workspace::AttachedImage {
        label: format!("{}×{} PNG", img.width, img.height),
        media_type: "image/png".to_string(),
        base64: base64_encode(&data),
        size_kb,
    })
}

/// Standard RFC 4648 base64 encoding without adding an extra crate dependency.
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Fallback for remote `@file` completion when the remote daemon/CLI doesn't support `file_suggestions`.
fn load_remote_files_fallback(session: SessionKey, project_path: String) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    perform(
        move || {
            d.with_conn(|c| c.find_files(&project_path, 400))
                .map(|res| res.files)
                .unwrap_or_default()
        },
        move |files| Msg::Term(TermMsg::FeedFilesLoaded(session, files)),
    )
}

/// Extract MCP server names and statuses from an `mcp_status` control response.
fn extract_mcp_servers(v: &serde_json::Value) -> Vec<protoagent_core::feed::McpServer> {
    let arr = v["servers"]
        .as_array()
        .or_else(|| v["mcpServers"].as_array())
        .or_else(|| v["mcp_servers"].as_array())
        .or_else(|| v.as_array());
    let mut out = Vec::new();
    for item in arr.into_iter().flatten() {
        let name = item["name"].as_str().unwrap_or_default();
        if !name.is_empty() {
            let status = item["status"]
                .as_str()
                .or_else(|| item["state"].as_str())
                .unwrap_or("unknown");
            out.push(protoagent_core::feed::McpServer {
                name: name.to_string(),
                status: status.to_string(),
            });
        }
    }
    out
}

/// Extract relative file paths from a `file_suggestions` control response.
fn extract_file_suggestions(v: &serde_json::Value) -> Vec<String> {
    let arr = v["suggestions"]
        .as_array()
        .or_else(|| v["files"].as_array())
        .or_else(|| v.as_array());
    let mut out = Vec::new();
    for item in arr.into_iter().flatten() {
        let p = item
            .as_str()
            .or_else(|| item["path"].as_str())
            .or_else(|| item["filePath"].as_str())
            .or_else(|| item["relativePath"].as_str());
        if let Some(s) = p {
            if !s.is_empty() {
                out.push(s.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{base64_encode, extract_file_suggestions, quote_path};

    #[test]
    fn extract_file_suggestions_handles_strings_and_objects() {
        let v1 = serde_json::json!({"suggestions": ["src/main.rs", "Cargo.toml"]});
        assert_eq!(
            extract_file_suggestions(&v1),
            vec!["src/main.rs", "Cargo.toml"]
        );
        let v2 = serde_json::json!({"files": [{"path": "a.rs"}, {"filePath": "b.rs"}]});
        assert_eq!(extract_file_suggestions(&v2), vec!["a.rs", "b.rs"]);
    }

    #[test]
    fn quote_path_wraps_only_when_needed() {
        assert_eq!(quote_path("/a/b.png"), "/a/b.png");
        assert_eq!(quote_path("/a b/c.png"), "'/a b/c.png'");
        assert_eq!(quote_path("/it's"), "'/it'\\''s'");
    }

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }
}
