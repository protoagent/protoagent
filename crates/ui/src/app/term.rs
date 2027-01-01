//! Terminal messages: daemon output, widget events, keyboard input, cursor blink.

use crate::*;

mod clipboard;
mod feed_cards;
mod feed_compose;
mod feed_control;
pub(crate) mod feed_strategy;
mod requests;
pub use clipboard::PastedUpload;
use clipboard::*;
use requests::*;

static UPLOAD_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Terminal messages, `Msg::Term`; worker and widget events carry the session id.
#[derive(Debug, Clone)]
pub enum TermMsg {
    /// a program in the terminal wrote the clipboard (OSC 52), live output only
    Clipboard(String),
    /// worker appended output to TermShared — trigger redraw
    Output(SessionKey),
    TailEnd(SessionKey),
    Conn(SessionKey, Conn),
    /// worker failed to resume an exited session (`None` clears the error)
    ResumeErr(SessionKey, Option<String>),
    Widget(SessionKey, TermWidgetMsg),
    Key(Vec<u8>),
    Paste,
    /// Ctrl+V in a remote session: the clipboard image as a file on the node, else ^V
    CtrlV,
    /// a clipboard image or dropped file(s) saved where the session's agent can read them
    PastePath(SessionKey, Result<PastedUpload, String>),
    /// a file dropped on the window: its path goes into the focused session as typed text
    FileDropped(std::path::PathBuf),
    Copy,
    /// second step of sending from the editor: Enter as a separate write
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
    /// set active model via the session's [`feed_strategy::FeedStrategy`]
    FeedSetModel(SessionKey, String),
    /// set reasoning effort level (`low` / `medium` / `high` / `max`) via the session's strategy
    FeedSetEffort(SessionKey, String),
    /// set a composite model's sub-role (e.g. planner / worker) via the session's strategy
    FeedSetSubModel(SessionKey, crate::workspace::SubModelRole, String),
    /// reply to `apply_flag_settings` for effort level
    FeedEffortSet(SessionKey, String, Result<serde_json::Value, String>),
    /// copy code block or diff text to clipboard
    FeedCopy(String),
    /// lazily format and copy a tool call's unified diff to clipboard (avoids per-frame allocation)
    FeedCopyToolDiff(SessionKey, String),
    /// remove an attached file or image from the composer by index
    FeedRemoveAttachment(SessionKey, usize),
    /// a pasted or dropped file/image finished copying (inline base64 or node path)
    FeedAttachmentReady {
        session: SessionKey,
        upload_id: u64,
        result: Result<crate::workspace::AttachedFile, String>,
    },
    /// step through previously sent prompts (`-1` older, `+1` newer)
    FeedHistory(SessionKey, i32),
    /// cycle permission mode (`Shift+Tab`: default → acceptEdits → plan [→ auto])
    FeedCycleMode(SessionKey),
    /// the feed's input line goes to the agent as its next message
    FeedSend(SessionKey),
    /// dismiss a stuck queued message bubble from the feed by its id
    FeedDismissQueued(SessionKey, u64),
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
    FeedControl(SessionKey, protoagent_protocol::SessionControl),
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
    /// update or clear the active mouse text selection in a headless feed
    FeedSelect(
        SessionKey,
        Option<crate::views::feed::selectable::SelectionRange>,
    ),
    /// result of `CollectSelection` operation triggered by `TermMsg::Copy` in a headless feed
    FeedSelectionCollected(Option<String>),
    /// auto-scroll the feed scrollable while dragging a text selection near/past viewport edges
    FeedAutoScroll(SessionKey, f32),
    /// update the minimap indicator from the feed scrollable's viewport (`0.0` = top, `1.0` = bottom)
    FeedScroll(SessionKey, f32),
    /// jump the feed scrollable to a visual ratio (`0.0` = top, `1.0` = bottom)
    FeedScrollTo(SessionKey, f32),
    /// copy the current feed text selection immediately on mouse release (copy-on-select)
    FeedCopySelection(SessionKey),
    /// lazily fetch a spilled blob chunk via `Request::BlobGet`
    FeedBlobGet {
        session: SessionKey,
        sha256: String,
        offset: u64,
        limit: u32,
    },
    /// reply to `FeedBlobGet`
    FeedBlobLoaded {
        session: SessionKey,
        sha256: String,
        offset: u64,
        result: Result<serde_json::Value, String>,
    },
    /// upload an image attachment via `Request::BlobPut`
    FeedBlobPut {
        session: SessionKey,
        mime: String,
        data_b64: String,
    },
    /// reply to `FeedBlobPut`
    FeedBlobUploaded {
        session: SessionKey,
        result: Result<protoagent_protocol::BlobRef, String>,
    },
    /// select a dynamic ACP permission option (`PermissionDecision::SelectOption`)
    FeedPermissionSelect {
        session: SessionKey,
        request_id: String,
        option_id: String,
    },
    /// update draft text for a pending ACP elicitation prompt
    FeedElicitationDraft(SessionKey, String, String),
    /// reply to an ACP elicitation request (`SessionControl::ElicitationReply`)
    FeedElicitationReply {
        session: SessionKey,
        request_id: String,
        action: String,
        content: Option<serde_json::Value>,
    },
    /// authenticate with an ACP auth method (`SessionControl::Authenticate`)
    FeedAuthenticate {
        session: SessionKey,
        method_id: String,
    },
    /// outbound vendor extension action (`SessionControl::ExtCommand`)
    FeedExtCommand {
        session: SessionKey,
        namespace: String,
        kind: String,
        payload: String,
    },
    /// completion of a serialized ACP `SessionPrompt` (+ any preceding `BlobPut` uploads)
    FeedPromptSent(SessionKey, Result<(), String>),
    /// daemon reply to `SessionControl::ElicitationReply`
    FeedElicitationReplied(SessionKey, String, Result<serde_json::Value, String>),
    /// daemon reply to `SessionControl::Authenticate`
    FeedAuthReplied(SessionKey, Result<serde_json::Value, String>),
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
            | TermMsg::FeedAttachmentReady { session: s, .. }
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
                        if let Some(paths) = files_from_clipboard(&mut cb) {
                            let Some((p, a)) = self.find(&k) else {
                                return Task::none();
                            };
                            let inline_images = p.resolved_kind(a).caps().headless_images;
                            let tasks: Vec<Task<Msg>> = paths
                                .into_iter()
                                .map(|path| {
                                    let is_img = image_file_spec(&path).is_some();
                                    let label = file_attachment_label(&path);
                                    let upload_id = self.begin_feed_upload(&k, label, is_img);
                                    attach_file(k.clone(), upload_id, path, inline_images)
                                })
                                .collect();
                            return Task::batch(tasks);
                        } else if let Some(text) = cb.get_text().ok().filter(|s| !s.is_empty()) {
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
                            let Some((p, a)) = self.find(&k) else {
                                return Task::none();
                            };
                            let inline_images = p.resolved_kind(a).caps().headless_images;
                            let label = format!("{}×{} PNG", img.width, img.height);
                            let upload_id = self.begin_feed_upload(&k, label, true);
                            return attach_clipboard_image(k, upload_id, img, inline_images);
                        }
                    }
                }
                TermMsg::FileDropped(path) => {
                    let Some(project_path) = self.ws.terms.get(&k).map(|t| t.project.path.clone())
                    else {
                        return Task::none();
                    };
                    if should_copy_dropped_file(&k.node, &project_path, &path) {
                        let Some((p, a)) = self.find(&k) else {
                            return Task::none();
                        };
                        let inline_images = p.resolved_kind(a).caps().headless_images;
                        let is_img = image_file_spec(&path).is_some();
                        let label = file_attachment_label(&path);
                        let upload_id = self.begin_feed_upload(&k, label, is_img);
                        return attach_file(k, upload_id, path, inline_images);
                    }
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
            TermMsg::TailEnd(session) => {
                if self.shows_feed(&session) {
                    return Task::none();
                }
                if self.should_ping_pong_tail_end(&session) {
                    if let Some(t) = self.ws.terms.get(&session) {
                        t.shared.lock().unwrap().pending_ping_pong = false;
                    }
                    return self.spawn_ping_pong(&session);
                }
                if let Some(t) = self.ws.terms.get(&session) {
                    t.shared.lock().unwrap().pending_ping_pong = true;
                }
                Task::none()
            }
            TermMsg::Widget(session, m) => self.on_term_widget(session, m),
            TermMsg::Conn(session, c) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if matches!(c, Conn::Exited { .. } | Conn::Lost) {
                        t.shared.lock().unwrap().pending_ping_pong = false;
                        t.queued.clear();
                    }
                    if let Conn::Exited { status, code } = &c {
                        let text = format!("session {status} (code {code})");
                        t.conn = c.clone();
                        self.push_event(&text, Some(session));
                        return Task::none();
                    }
                    t.conn = c;
                }
                self.maybe_init_feed(&session)
            }
            TermMsg::ResumeErr(session, err) => {
                if let Some(msg) = &err {
                    self.push_event(&format!("resume failed: {msg}"), Some(session.clone()));
                }
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.resume_err = err;
                }
                Task::none()
            }
            TermMsg::Key(bytes) => {
                if let Some(t) = self.ws.focused() {
                    // input goes to the live screen rather than scrolled history; clear selection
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
                if let Some(paths) = files_from_clipboard(&mut cb) {
                    return paste_files(t.session.clone(), paths, true);
                }
                if let Some(text) = cb.get_text().ok().filter(|s| !s.is_empty()) {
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
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if let Some(paths) = files_from_clipboard(&mut cb) {
                        return paste_files(t.session.clone(), paths, true);
                    }
                    if let Ok(img) = cb.get_image() {
                        return paste_image(t.session.clone(), img);
                    }
                }
                Task::done(Msg::Term(TermMsg::Key(vec![0x16])))
            }
            TermMsg::PastePath(session, r) => {
                let Some(t) = self.ws.terms.get(&session) else {
                    return Task::none();
                };
                match r {
                    Ok(upload) => {
                        let bracketed = t.shared.lock().unwrap().bracketed_paste();
                        term_cmd(
                            &session,
                            TermCmd::Input(paste_bytes(&upload.paste_text, bracketed)),
                        );
                        let notice = format_upload_notice(&upload.files);
                        self.push_event(&notice, Some(session));
                    }
                    Err(e) => self.push_event(&format!("file upload failed: {e}"), Some(session)),
                }
                Task::none()
            }
            TermMsg::FileDropped(path) => {
                let Some(t) = self.ws.focused() else {
                    return Task::none();
                };
                if should_copy_dropped_file(&t.session.node, &t.project.path, &path) {
                    return paste_files(t.session.clone(), vec![path], true);
                }
                let bracketed = t.shared.lock().unwrap().bracketed_paste();
                // trailing space separates several dropped files
                let text = format!("{} ", quote_path(&path.display().to_string()));
                term_cmd(&t.session, TermCmd::Input(paste_bytes(&text, bracketed)));
                Task::none()
            }
            TermMsg::Copy => {
                if let Some(t) = self.ws.focused() {
                    if t.feed_selection.is_some() {
                        let op = crate::views::feed::selectable::CollectSelection::new(
                            t.session.clone(),
                        );
                        return iced::advanced::widget::operate(op)
                            .map(|text| Msg::Term(TermMsg::FeedSelectionCollected(text)));
                    }
                    if self.shows_feed(&t.session) {
                        if let Some(s) = t.draft_editor.selection().filter(|s| !s.is_empty()) {
                            let ok = super::window::set_clipboard(s);
                            self.push_event(
                                if ok {
                                    "selection copied"
                                } else {
                                    "clipboard unavailable"
                                },
                                None,
                            );
                            return Task::none();
                        }
                    }
                }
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
            TermMsg::FeedSelect(session, range) => {
                if let Some(t) = self.run_feed_pane_mut(&session) {
                    t.feed_selection = range;
                }
                Task::none()
            }
            TermMsg::FeedAutoScroll(session, dy) => {
                // The feed `scrollable` uses `.anchor_bottom()` (`Anchor::End`), where `offset_y`
                // grows upward from the bottom, so content-space `dy` is negated.
                iced::widget::operation::scroll_by(
                    crate::views::feed::feed_scroll_id(&session),
                    iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: -dy },
                )
            }
            TermMsg::FeedScroll(session, ratio) => {
                let ratio = if ratio.is_finite() {
                    ratio.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if let Some(t) = self.run_feed_pane_mut(&session) {
                    if (t.feed_scroll_ratio - ratio).abs() > 0.005 {
                        t.feed_scroll_ratio = ratio;
                    }
                }
                Task::none()
            }
            TermMsg::FeedScrollTo(session, ratio) => {
                let ratio = ratio.clamp(0.0, 1.0);
                if let Some(t) = self.run_feed_pane_mut(&session) {
                    t.feed_scroll_ratio = ratio;
                }
                // `Anchor::End` reverses relative Y internally (`0.0` = bottom, `1.0` = top).
                iced::widget::operation::snap_to(
                    crate::views::feed::feed_scroll_id(&session),
                    iced::widget::scrollable::RelativeOffset {
                        x: Some(0.0),
                        y: Some(1.0 - ratio),
                    },
                )
            }
            TermMsg::FeedCopySelection(session) => {
                let op = crate::views::feed::selectable::CollectSelection::new(session);
                iced::advanced::widget::operate(op)
                    .map(|text| Msg::Term(TermMsg::FeedSelectionCollected(text)))
            }
            TermMsg::FeedSelectionCollected(text) => {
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
                    None => self.push_event("nothing selected", None),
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
            msg @ (TermMsg::FeedDraft(..)
            | TermMsg::FeedEditorAction(..)
            | TermMsg::FeedCompleteMove(..)
            | TermMsg::FeedCompletePick(..)
            | TermMsg::FeedCompleteDismiss(..)
            | TermMsg::FeedInsertPrefix(..)
            | TermMsg::FeedFilesLoaded(..)
            | TermMsg::FeedRemoteFilesLoaded(..)
            | TermMsg::FeedCopy(..)
            | TermMsg::FeedCopyToolDiff(..)
            | TermMsg::FeedRemoveAttachment(..)
            | TermMsg::FeedAttachmentReady { .. }
            | TermMsg::FeedHistory(..)
            | TermMsg::FeedSend(..)
            | TermMsg::FeedDismissQueued(..)) => self.handle_feed_compose(msg),
            msg @ (TermMsg::FeedSetModel(..)
            | TermMsg::FeedSetEffort(..)
            | TermMsg::FeedSetSubModel(..)
            | TermMsg::FeedEffortSet(..)
            | TermMsg::FeedCycleMode(..)
            | TermMsg::FeedStop(..)
            | TermMsg::FeedStopped(..)
            | TermMsg::FeedStopTask(..)
            | TermMsg::FeedTaskStopped(..)
            | TermMsg::FeedMcpToggle(..)
            | TermMsg::FeedMcpLoaded(..)
            | TermMsg::FeedModels(..)
            | TermMsg::FeedModelsLoaded(..)
            | TermMsg::FeedControl(..)
            | TermMsg::FeedControlled(..)
            | TermMsg::FeedRewind(..)
            | TermMsg::FeedRewound(..)
            | TermMsg::FeedRewindCancel(..)
            | TermMsg::FeedBlobGet { .. }
            | TermMsg::FeedBlobLoaded { .. }
            | TermMsg::FeedBlobPut { .. }
            | TermMsg::FeedBlobUploaded { .. }
            | TermMsg::FeedPermissionSelect { .. }
            | TermMsg::FeedElicitationDraft(..)
            | TermMsg::FeedElicitationReply { .. }
            | TermMsg::FeedAuthenticate { .. }
            | TermMsg::FeedExtCommand { .. }
            | TermMsg::FeedPromptSent(..)
            | TermMsg::FeedElicitationReplied(..)
            | TermMsg::FeedAuthReplied(..)) => self.handle_feed_control(msg),
            msg @ (TermMsg::FeedEdit(..)
            | TermMsg::FeedEditAction(..)
            | TermMsg::FeedFold(..)
            | TermMsg::FeedSplitDiff(..)
            | TermMsg::FeedAnswered(..)
            | TermMsg::FeedPick(..)
            | TermMsg::FeedDenyWith(..)
            | TermMsg::FeedAnswer(..)) => self.handle_feed_cards(msg),
        }
    }

    /// Terminal widget events (mouse, links, focus).
    pub(crate) fn on_term_widget(&mut self, session: SessionKey, m: TermWidgetMsg) -> Task<Msg> {
        match m {
            TermWidgetMsg::Focus => self.focus_session_pane(&session),
            TermWidgetMsg::MousePress(bytes) => {
                let task = self.focus_session_pane(&session);
                term_cmd(&session, TermCmd::Input(bytes));
                task
            }
            TermWidgetMsg::Input(bytes) => {
                term_cmd(&session, TermCmd::Input(bytes));
                Task::none()
            }
            TermWidgetMsg::OpenUrl(url) => Task::batch([
                self.focus_session_pane(&session),
                Task::done(crate::app::open_url_msg(&session.node, &url)),
            ]),
            TermWidgetMsg::Changed => Task::none(),
            TermWidgetMsg::Selected(text) => {
                if !super::window::set_clipboard(text) {
                    self.push_event("clipboard unavailable", None);
                }
                Task::none()
            }
        }
    }

    /// Activates the session pane and clears focus from `iced` widgets (e.g. `text_editor`
    /// in an adjacent feed) when the active pane is a raw terminal.
    pub(in crate::app) fn focus_session_pane(&mut self, session: &SessionKey) -> Task<Msg> {
        if let Some((pane, i)) = self.ws.locate(session) {
            self.ws.activate(pane, i);
        }
        self.unfocus_for_pane(None)
    }

    /// Clears focus from `iced` widgets when focus moves to another pane or
    /// a raw terminal (so a hidden or adjacent `text_editor` does not intercept keys).
    pub(in crate::app) fn unfocus_for_pane(&self, prev: Option<&SessionKey>) -> Task<Msg> {
        let Some(cur) = self.ws.focused_key() else {
            return Task::none();
        };
        let switched = prev.is_some_and(|p| p != cur);
        let raw_term = !self.shows_feed(cur) && !cur.is_tool_tab();
        if (switched && !cur.is_tool_tab()) || raw_term {
            iced::widget::operation::focus(iced::widget::Id::unique())
        } else {
            Task::none()
        }
    }

    /// Returns `true` when `TailEnd` should trigger the TUI SIGWINCH ping-pong resize.
    /// Skipped for headless sessions, exited sessions, unfocused windows/panes, and panes that
    /// do not currently own the PTY geometry.
    pub(crate) fn should_ping_pong_tail_end(&self, session: &SessionKey) -> bool {
        if self.shows_feed(session) || !self.window_focused {
            return false;
        }
        self.ws.terms.get(session).is_some_and(|t| {
            if matches!(t.conn, Conn::Exited { .. }) {
                return false;
            }
            let s = t.shared.lock().unwrap();
            s.focused && s.reclaim().is_none()
        })
    }

    /// Spawns a SIGWINCH ping-pong resize for `session` so TUIs repaint their scroll region
    /// and screen after attach without holding a pooled daemon connection across the sleep.
    fn spawn_ping_pong(&self, session: &SessionKey) -> Task<Msg> {
        let Some(t) = self.ws.terms.get(session) else {
            return Task::none();
        };
        let shared = std::sync::Arc::clone(&t.shared);
        let (id, d) = (t.session.id.clone(), Daemon::for_node(&t.session.node));
        perform(
            move || {
                let (c0, r0) = {
                    let s = shared.lock().unwrap();
                    if !s.focused || s.reclaim().is_some() {
                        return;
                    }
                    s.want()
                };
                if r0 <= 1 {
                    return;
                }
                let shrunk = (c0, r0 - 1);
                if d.with_conn(|conn| conn.resize(&id, shrunk.0, shrunk.1))
                    .is_err()
                {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(120));
                // Re-read: a fit during the sleep updates the restored size. If focus
                // moved away during the sleep, still restore when the PTY is still at
                // our shrunk size so we never leave it 1 row short — without overwriting
                // another client's resize.
                let target = {
                    let s = shared.lock().unwrap();
                    if s.focused {
                        Some(s.want())
                    } else if (s.cols() as u16, s.rows() as u16) == shrunk {
                        Some((c0, r0))
                    } else {
                        None
                    }
                };
                if let Some((c, r)) = target {
                    let _ = d.with_conn(|conn| conn.resize(&id, c, r));
                }
            },
            |_| Msg::Noop,
        )
    }

    /// Runs a deferred `TailEnd` ping-pong once the focused pane is eligible again.
    pub(crate) fn flush_pending_ping_pong(&mut self) -> Task<Msg> {
        let Some(key) = self.ws.focused_key().cloned() else {
            return Task::none();
        };
        if self
            .ws
            .terms
            .get(&key)
            .is_some_and(|t| t.shared.lock().unwrap().pending_ping_pong)
            && self.should_ping_pong_tail_end(&key)
        {
            if let Some(t) = self.ws.terms.get(&key) {
                t.shared.lock().unwrap().pending_ping_pong = false;
            }
            return self.spawn_ping_pong(&key);
        }
        Task::none()
    }

    /// Purely derives composer model catalog and CLI defaults (`--model`, `--effort`) from
    /// `App` + `node` + resolved `AgentKind` + `Assignment` via [`feed_strategy::FeedStrategy`].
    pub(crate) fn composer_defaults_for_node(
        &self,
        node: &NodeId,
        kind: protoagent_core::agent::AgentKind,
        a: &Assignment,
    ) -> crate::views::feed::ComposerDefaults {
        let sk = self.project_of_assignment(&a.id).map(|p| p.session(&a.id));
        if let Some(sk) = sk {
            if let Some(term) = self.ws.terms.get(&sk) {
                let s = term.shared.lock().unwrap();
                let f = s.feed.lock().unwrap();
                if f.feed().capabilities.is_some() {
                    return feed_strategy::AcpFeedStrategy::composer_defaults_from_feed(f.feed());
                }
            }
        }
        let catalogs = feed_strategy::ModelCatalogs {
            node: self.launch.node_catalogs(node),
        };
        feed_strategy::for_agent(kind).composer_defaults(kind, a, catalogs)
    }

    fn project_of_assignment(&self, assignment_id: &str) -> Option<ProjectKey> {
        self.states
            .iter()
            .find(|(_, p)| p.assignments.iter().any(|a| a.id == assignment_id))
            .map(|(k, _)| k.clone())
    }

    #[cfg(test)]
    pub(crate) fn composer_defaults(&self, a: &Assignment) -> crate::views::feed::ComposerDefaults {
        self.composer_defaults_for_node(
            &NodeId::local(),
            protoagent_core::agent::AgentKind::from_name(&a.agent),
            a,
        )
    }

    /// Records an in-flight copy/upload chip in a feed composer and returns its unique id.
    fn begin_feed_upload(&mut self, session: &SessionKey, label: String, is_image: bool) -> u64 {
        let id = UPLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.ws.terms.get_mut(session) {
            t.uploading.push(crate::workspace::PendingUpload {
                id,
                label,
                is_image,
            });
        }
        id
    }

    /// Initializes feed composer metadata (slash commands, and `initialize` control request for
    /// agents with `control_requests`) once both the session's project state and connection are
    /// ready. Called from both `TermMsg::Conn` and `NavMsg::ProjectLoaded` so event order does
    /// not matter.
    pub(in crate::app) fn maybe_init_feed(&mut self, session: &SessionKey) -> Task<Msg> {
        let Some((already_init, connected, proj)) = self.ws.terms.get(session).map(|t| {
            (
                t.init_requested,
                matches!(t.conn, Conn::Connected),
                t.project.clone(),
            )
        }) else {
            return Task::none();
        };
        if already_init || !self.shows_feed(session) {
            return Task::none();
        }
        // Pre-seed `/` commands from the project's `.claude/` snapshot so autocomplete
        // works immediately before `initialize` replies.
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
            if let Some(t) = self.ws.terms.get_mut(session) {
                if t.commands.is_empty() {
                    t.commands = pre;
                }
            }
        }
        let Some(kind) = self.find(session).map(|(p, a)| p.resolved_kind(a)) else {
            return Task::none();
        };
        if feed_strategy::for_agent(kind).supports_live_catalog() {
            if !connected {
                return Task::none();
            }
            if let Some(t) = self.ws.terms.get_mut(session) {
                t.init_requested = true;
            }
            return self.handle_term(TermMsg::FeedModels(session.clone()));
        }
        if let Some(t) = self.ws.terms.get_mut(session) {
            t.init_requested = true;
        }
        Task::none()
    }
}

/// Whether a dropped file should be copied/uploaded to the session node instead of referenced
/// in place. Only local non-image files already inside the session's project keep an in-place
/// path/`@file` reference.
pub(in crate::app) fn should_copy_dropped_file(
    node: &NodeId,
    project_path: &str,
    path: &std::path::Path,
) -> bool {
    image_file_spec(path).is_some()
        || !node.is_local()
        || project_path.is_empty()
        || !path.starts_with(project_path)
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
    fn open_launch_and_role_edit_fetch_catalog_async_without_sync_fs_scan() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("pa-cat-ui-{}", std::process::id()));
        let agents_dir = dir.join(".gemini/agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(agents_dir.join("sync-canary.md"), "# canary\n").unwrap();

        let proj = ProjectKey::local(dir.to_string_lossy().as_ref());
        let mut app = App {
            screen: Screen::Project(proj.clone()),
            ..Default::default()
        };

        let t_launch = app.handle_view(ViewMsg::OpenLaunch);
        assert!(t_launch.units() >= 1, "OpenLaunch fetches catalog async");
        assert!(
            app.launch
                .custom_agents_for(&NodeId::local(), protoagent_core::agent::AgentKind::Agy)
                .is_empty(),
            "OpenLaunch must not scan agy_custom_agents synchronously"
        );

        let t_role = app.handle_roles(RoleMsg::Edit {
            project: proj,
            role: None,
        });
        assert!(t_role.units() >= 1, "RoleMsg::Edit fetches catalog async");
        assert!(
            app.launch
                .custom_agents_for(&NodeId::local(), protoagent_core::agent::AgentKind::Agy)
                .is_empty(),
            "RoleMsg::Edit must not scan agy_custom_agents synchronously"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn composer_defaults_derived_systemically_for_all_agents() {
        use super::*;
        let mut app = App::default();

        // Agy: fallback catalog + CLI flags, then live refresh via AgentCatalogLoaded.
        let agy = Assignment {
            id: "agy1".into(),
            agent: "agy".into(),
            headless: true,
            args: vec![
                "--model".into(),
                "gemini-4-neon".into(),
                "--effort".into(),
                "high".into(),
            ],
            ..Default::default()
        };
        let d = app.composer_defaults(&agy);
        assert!(!d.models.is_empty());
        assert!(!d.models[0].effort_levels.is_empty());
        let orch = d
            .models
            .iter()
            .find(|m| m.value == "gemini-pro-orchestrator-neon")
            .expect("orchestrator fallback model present");
        assert!(orch.effort_levels.is_empty());
        assert_eq!(
            orch.sub_roles,
            &[
                crate::workspace::SubModelRole::Planner,
                crate::workspace::SubModelRole::Executor
            ]
        );
        assert_eq!(d.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(d.effort.as_deref(), Some("high"));

        let agy_orch = Assignment {
            id: "agy-orch".into(),
            agent: "agy".into(),
            headless: true,
            args: vec![
                "--model".into(),
                "gemini-pro-orchestrator-neon".into(),
                "--effort".into(),
                "low".into(),
                "--settings".into(),
                r#"{"orchestrator":{"planner":"gemini-4-neon-high","executor":"gemini-4-hydrogen-medium"}}"#.into(),
            ],
            ..Default::default()
        };
        let d_orch = app.composer_defaults(&agy_orch);
        assert_eq!(
            d_orch.model.as_deref(),
            Some("gemini-pro-orchestrator-neon")
        );
        assert_eq!(d_orch.effort, None);
        assert!(!d_orch.sub_model_options.is_empty());
        assert_eq!(
            d_orch
                .sub_models
                .get(&crate::workspace::SubModelRole::Planner)
                .map(String::as_str),
            Some("gemini-4-neon-high")
        );
        assert_eq!(
            d_orch
                .sub_models
                .get(&crate::workspace::SubModelRole::Executor)
                .map(String::as_str),
            Some("gemini-4-hydrogen-medium")
        );

        let _ = app.update(Msg::View(ViewMsg::AgentCatalogLoaded {
            node: NodeId::local(),
            catalogs: Some(vec![protoagent_protocol::AgentCatalog {
                kind: protoagent_core::agent::AgentKind::Agy,
                models: vec![protoagent_protocol::CatalogModel {
                    id: "gemini-4-custom".into(),
                    label: "Custom".into(),
                    efforts: vec!["low".into(), "high".into()],
                }],
                custom_agents: Vec::new(),
            }]),
        }));
        let d2 = app.composer_defaults(&agy);
        assert_eq!(d2.models.len(), 1);
        assert_eq!(d2.models[0].value, "gemini-4-custom");
        assert_eq!(d2.models[0].effort_levels, vec!["low", "high"]);

        // Remote nodes keep isolated catalogs: local custom models never leak to a remote node.
        let remote = NodeId::new("remote-a");
        let d_remote =
            app.composer_defaults_for_node(&remote, protoagent_core::agent::AgentKind::Agy, &agy);
        assert!(
            d_remote.models.iter().all(|m| m.value != "gemini-4-custom"),
            "local catalog must not leak into remote node"
        );
        let _ = app.update(Msg::View(ViewMsg::AgentCatalogLoaded {
            node: remote.clone(),
            catalogs: Some(vec![protoagent_protocol::AgentCatalog {
                kind: protoagent_core::agent::AgentKind::Agy,
                models: vec![protoagent_protocol::CatalogModel {
                    id: "gemini-4-remote".into(),
                    label: "Remote".into(),
                    efforts: vec!["medium".into()],
                }],
                custom_agents: vec!["remote-agent".into()],
            }]),
        }));
        let d_remote_loaded =
            app.composer_defaults_for_node(&remote, protoagent_core::agent::AgentKind::Agy, &agy);
        assert_eq!(d_remote_loaded.models.len(), 1);
        assert_eq!(d_remote_loaded.models[0].value, "gemini-4-remote");
        assert_eq!(
            app.launch
                .custom_agents_for(&remote, protoagent_core::agent::AgentKind::Agy),
            &["remote-agent".to_string()]
        );
        assert!(app
            .launch
            .custom_agents_for(&NodeId::local(), protoagent_core::agent::AgentKind::Agy)
            .is_empty());

        let agy_no_model = Assignment {
            id: "agy2".into(),
            agent: "agy".into(),
            headless: true,
            args: vec!["--effort".into(), "low".into()],
            ..Default::default()
        };
        let d_no_model = app.composer_defaults(&agy_no_model);
        assert!(d_no_model.effort_requires_model);
        assert_eq!(d_no_model.effort, None);

        // Claude: immediate fallback catalog + CLI flags before `initialize` replies.
        let claude = Assignment {
            id: "c1".into(),
            agent: "claude".into(),
            headless: true,
            args: vec![
                "--model".into(),
                "opus".into(),
                "--effort".into(),
                "max".into(),
            ],
            ..Default::default()
        };
        let dc = app.composer_defaults(&claude);
        assert!(dc.models.iter().any(|m| m.value == "opus"));
        assert_eq!(dc.model.as_deref(), Some("opus"));
        assert_eq!(dc.effort.as_deref(), Some("max"));
        assert!(dc.sub_model_options.is_empty());
        assert!(dc.sub_models.is_empty());

        // Codex: model catalog + `-c model_reasoning_effort=<v>` parsed via LaunchOpts.
        let codex = Assignment {
            id: "x1".into(),
            agent: "codex".into(),
            args: vec![
                "--model".into(),
                "gpt-5-codex".into(),
                "-c".into(),
                "model_reasoning_effort=medium".into(),
            ],
            ..Default::default()
        };
        let dx = app.composer_defaults(&codex);
        assert!(dx.models.iter().any(|m| m.value == "gpt-5-codex"));
        assert_eq!(dx.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(dx.effort.as_deref(), Some("medium"));

        // Generic: empty defaults.
        let generic = Assignment {
            id: "g1".into(),
            agent: "bash".into(),
            ..Default::default()
        };
        let dg = app.composer_defaults(&generic);
        assert!(dg.models.is_empty());
        assert!(dg.model.is_none());
        assert!(dg.effort.is_none());
    }

    #[test]
    fn resolved_kind_from_session_info_drives_composer_and_caps() {
        use crate::{App, NodeId, ProjectKey, ProjectState};
        use protoagent_core::store::Assignment;

        let mut app = App::default();
        let pk = ProjectKey::local("/proj");
        let a = Assignment {
            id: "w1".into(),
            agent: "work".into(),
            args: vec![
                "--model".into(),
                "opus".into(),
                "--effort".into(),
                "high".into(),
            ],
            headless: true,
            ..Default::default()
        };
        let mut st = ProjectState {
            node: NodeId::local(),
            path: "/proj".into(),
            assignments: vec![a.clone()],
            ..Default::default()
        };
        st.set_sessions(&std::sync::Arc::new(vec![
            protoagent_protocol::SessionInfo {
                name: "w1".into(),
                profile: Some("work".into()),
                agent_kind: Some(protoagent_core::agent::AgentKind::Claude),
                status: protoagent_protocol::Status::Running,
                ..Default::default()
            },
        ]));
        app.states.insert(pk, st);

        let sk = ProjectKey::local("/proj").session("w1");
        assert!(app.shows_feed(&sk));
        let (p, found_a) = app.find(&sk).unwrap();
        let kind = p.resolved_kind(found_a);
        assert_eq!(kind, protoagent_core::agent::AgentKind::Claude);
        assert!(kind.caps().headless_images);
        assert!(kind.caps().supports_no_settings);
        assert!(!kind.caps().effort_requires_model);

        let defaults = app.composer_defaults_for_node(&sk.node, kind, found_a);
        assert_eq!(defaults.model.as_deref(), Some("opus"));
        assert_eq!(defaults.effort.as_deref(), Some("high"));

        // `LaunchOpts::args_for` respects resolved Claude kind for custom profile name "work".
        let opts = crate::persist::LaunchOpts {
            no_settings: true,
            ..Default::default()
        };
        assert_eq!(
            opts.args_for(kind),
            vec![
                "--dangerously-skip-permissions".to_string(),
                "--setting-sources".to_string(),
                String::new(),
            ]
        );
    }

    #[test]
    fn tail_end_ping_pong_skips_headless_unfocused_and_non_owning_panes() {
        use crate::{workspace::TermScreen, App, NodeId, ProjectKey, ProjectState};
        use protoagent_core::store::Assignment;

        let mut app = App::default();
        let pk = ProjectKey::local("/proj");
        let headless_sk = pk.session("h1");
        let pty_sk = pk.session("p1");
        app.states.insert(
            pk.clone(),
            ProjectState {
                node: NodeId::local(),
                path: "/proj".into(),
                assignments: vec![
                    Assignment {
                        id: "h1".into(),
                        agent: "claude".into(),
                        headless: true,
                        ..Default::default()
                    },
                    Assignment {
                        id: "p1".into(),
                        agent: "claude".into(),
                        headless: false,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        app.ws.terms.insert(
            headless_sk.clone(),
            TermScreen::new(pk.clone(), headless_sk.clone()),
        );
        app.ws
            .terms
            .insert(pty_sk.clone(), TermScreen::new(pk.clone(), pty_sk.clone()));

        assert!(!app.should_ping_pong_tail_end(&headless_sk));
        assert!(app.should_ping_pong_tail_end(&pty_sk));

        app.window_focused = false;
        assert!(!app.should_ping_pong_tail_end(&pty_sk));
        app.window_focused = true;

        app.ws.terms[&pty_sk].shared.lock().unwrap().focused = false;
        assert!(!app.should_ping_pong_tail_end(&pty_sk));
        app.ws.terms[&pty_sk].shared.lock().unwrap().focused = true;

        // Another client's size is on the PTY: this pane does not own it yet.
        app.ws.terms[&pty_sk]
            .shared
            .lock()
            .unwrap()
            .set_pty(120, 40);
        assert!(!app.should_ping_pong_tail_end(&pty_sk));

        // Restore matching PTY size, then mark the session exited.
        app.ws.terms[&pty_sk].shared.lock().unwrap().set_pty(80, 24);
        assert!(app.should_ping_pong_tail_end(&pty_sk));
        app.ws.terms.get_mut(&pty_sk).unwrap().conn = crate::Conn::Exited {
            status: "stopped".into(),
            code: 0,
        };
        assert!(!app.should_ping_pong_tail_end(&pty_sk));
    }

    #[test]
    fn skipped_tail_end_defers_ping_pong_until_focus() {
        use crate::{workspace::TermScreen, App, NodeId, ProjectKey, ProjectState, TermMsg};
        use protoagent_core::store::Assignment;

        let mut app = App::default();
        let pk = ProjectKey::local("/proj");
        let headless_sk = pk.session("h1");
        let pty_sk = pk.session("p1");
        app.states.insert(
            pk.clone(),
            ProjectState {
                node: NodeId::local(),
                path: "/proj".into(),
                assignments: vec![
                    Assignment {
                        id: "h1".into(),
                        agent: "claude".into(),
                        headless: true,
                        ..Default::default()
                    },
                    Assignment {
                        id: "p1".into(),
                        agent: "claude".into(),
                        headless: false,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        app.ws.open(&pk, &pty_sk, None);
        app.ws.terms.insert(
            headless_sk.clone(),
            TermScreen::new(pk.clone(), headless_sk.clone()),
        );

        // Headless feed never defers a ping-pong.
        let _ = app.handle_term(TermMsg::TailEnd(headless_sk.clone()));
        assert!(
            !app.ws.terms[&headless_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );

        // Unfocused window: TailEnd defers ping-pong.
        app.window_focused = false;
        let _ = app.handle_term(TermMsg::TailEnd(pty_sk.clone()));
        assert!(
            app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );

        // Still unfocused: flush leaves it pending.
        let _ = app.flush_pending_ping_pong();
        assert!(
            app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );

        // Unfocused pane inside a focused window: still deferred.
        app.window_focused = true;
        app.ws.terms[&pty_sk].shared.lock().unwrap().focused = false;
        let _ = app.flush_pending_ping_pong();
        assert!(
            app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );

        // Non-owning PTY geometry: still deferred.
        app.ws.terms[&pty_sk].shared.lock().unwrap().focused = true;
        app.ws.terms[&pty_sk]
            .shared
            .lock()
            .unwrap()
            .set_pty(120, 40);
        let _ = app.flush_pending_ping_pong();
        assert!(
            app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );

        // Once focused with matching PTY size, flush consumes the flag.
        app.ws.terms[&pty_sk].shared.lock().unwrap().set_pty(80, 24);
        let _ = app.flush_pending_ping_pong();
        assert!(
            !app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );
        // Second call is a no-op.
        let _ = app.flush_pending_ping_pong();
        assert!(
            !app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );

        // Conn::Lost and Conn::Exited clear any stale deferred ping-pong.
        app.ws.terms[&pty_sk]
            .shared
            .lock()
            .unwrap()
            .pending_ping_pong = true;
        let _ = app.handle_term(TermMsg::Conn(pty_sk.clone(), crate::Conn::Lost));
        assert!(
            !app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );

        app.ws.terms[&pty_sk]
            .shared
            .lock()
            .unwrap()
            .pending_ping_pong = true;
        let _ = app.handle_term(TermMsg::Conn(
            pty_sk.clone(),
            crate::Conn::Exited {
                status: "stopped".into(),
                code: 0,
            },
        ));
        assert!(
            !app.ws.terms[&pty_sk]
                .shared
                .lock()
                .unwrap()
                .pending_ping_pong
        );
    }

    #[test]
    fn image_file_spec_classifies_inline_copied_and_non_images() {
        use super::clipboard::image_file_spec;
        use std::path::Path;

        for (p, media, ext) in [
            ("shot.png", Some("image/png"), "png"),
            ("SHOT.JPG", Some("image/jpeg"), "jpg"),
            ("photo.jpeg", Some("image/jpeg"), "jpg"),
            ("anim.gif", Some("image/gif"), "gif"),
            ("pic.webp", Some("image/webp"), "webp"),
            ("raw.bmp", None, "bmp"),
            ("scan.heic", None, "heic"),
            ("vec.svg", None, "svg"),
        ] {
            let spec = image_file_spec(Path::new(p)).expect(p);
            assert_eq!(spec.inline_media_type, media, "{p}");
            assert_eq!(spec.ext, ext, "{p}");
        }

        for p in ["main.rs", "notes.txt", "README", "dir/noext"] {
            assert!(image_file_spec(Path::new(p)).is_none(), "{p}");
        }
    }

    #[test]
    fn build_file_attachment_copies_immediately_so_source_can_be_deleted() {
        use super::clipboard::build_file_attachment;
        use crate::workspace::AttachmentPayload;
        use crate::NodeId;

        let dir = std::env::temp_dir().join(format!("pa-img-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png_src = dir.join("shot.png");
        let heic_src = dir.join("shot.heic");
        let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-bytes";
        let heic_bytes = b"fake-heic-bytes";
        std::fs::write(&png_src, png_bytes).unwrap();
        std::fs::write(&heic_src, heic_bytes).unwrap();

        let node = NodeId::local();
        let inline_png = build_file_attachment(&node, &png_src, true).unwrap();
        let copied_png = build_file_attachment(&node, &png_src, false).unwrap();
        let fallback_heic = build_file_attachment(&node, &heic_src, true).unwrap();

        // Delete sources immediately after building attachments.
        std::fs::remove_file(&png_src).unwrap();
        std::fs::remove_file(&heic_src).unwrap();

        match inline_png.payload {
            AttachmentPayload::Inline { media_type, base64 } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(base64, super::base64_encode(png_bytes));
            }
            other => panic!("expected inline payload, got {other:?}"),
        }

        let copied_png_path = match copied_png.payload {
            AttachmentPayload::NodePath(p) => p,
            other => panic!("expected node path payload, got {other:?}"),
        };
        assert_ne!(std::path::Path::new(&copied_png_path), png_src.as_path());
        assert_eq!(std::fs::read(&copied_png_path).unwrap(), png_bytes);

        let fallback_heic_path = match fallback_heic.payload {
            AttachmentPayload::NodePath(p) => p,
            other => panic!("expected node path fallback for heic, got {other:?}"),
        };
        assert_ne!(
            std::path::Path::new(&fallback_heic_path),
            heic_src.as_path()
        );
        assert_eq!(std::fs::read(&fallback_heic_path).unwrap(), heic_bytes);

        let _ = std::fs::remove_file(&copied_png_path);
        let _ = std::fs::remove_file(&fallback_heic_path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_file_attachment_copies_non_image_files_preserving_name_and_size() {
        use super::clipboard::build_file_attachment;
        use crate::workspace::AttachmentPayload;
        use crate::NodeId;

        let dir = std::env::temp_dir().join(format!("pa-file-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("error report (final).log");
        let bytes = b"line 1\nline 2\nline 3\n";
        std::fs::write(&src, bytes).unwrap();

        let att = build_file_attachment(&NodeId::local(), &src, true).unwrap();
        std::fs::remove_file(&src).unwrap();

        assert!(!att.is_image);
        assert_eq!(att.label, "error report (final).log");
        assert_eq!(att.size_bytes, bytes.len() as u64);
        let copied = match att.payload {
            AttachmentPayload::NodePath(p) => p,
            other => panic!("expected node path payload for non-image file, got {other:?}"),
        };
        let copied_name = std::path::Path::new(&copied)
            .file_name()
            .unwrap()
            .to_string_lossy();
        assert!(
            copied_name.ends_with(".log"),
            "copied filename should preserve extension: {copied_name}"
        );
        assert_eq!(std::fs::read(&copied).unwrap(), bytes);

        let _ = std::fs::remove_file(&copied);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn should_copy_dropped_file_rules() {
        use super::should_copy_dropped_file;
        use crate::NodeId;
        use std::path::Path;

        let local = NodeId::local();
        let remote = NodeId::new("node-b");

        assert!(!should_copy_dropped_file(
            &local,
            "/proj",
            Path::new("/proj/src/main.rs")
        ));
        assert!(should_copy_dropped_file(
            &local,
            "/proj",
            Path::new("/proj/assets/shot.png")
        ));
        assert!(should_copy_dropped_file(
            &local,
            "/proj",
            Path::new("/tmp/notes.txt")
        ));
        assert!(should_copy_dropped_file(
            &local,
            "/proj",
            Path::new("/proj2/src/main.rs")
        ));
        assert!(should_copy_dropped_file(
            &remote,
            "/proj",
            Path::new("/proj/src/main.rs")
        ));
    }

    #[test]
    fn build_upload_filename_preserves_extensions_for_cyrillic_and_edge_cases() {
        use super::clipboard::build_upload_filename;

        let check_safe = |name: &str| {
            assert!(
                name.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
                "unsafe upload filename: {name:?}"
            );
        };

        let cyr_img = build_upload_filename(100, 1, Some("скриншот.png"), "bin");
        assert_eq!(cyr_img, "paste-100-1.png");
        check_safe(&cyr_img);

        let mixed = build_upload_filename(100, 2, Some("Снимок экрана 2026.PNG"), "bin");
        assert_eq!(mixed, "paste-100-2-2026.png");
        check_safe(&mixed);

        let makefile = build_upload_filename(100, 3, Some("Makefile"), "bin");
        assert_eq!(makefile, "paste-100-3-Makefile");
        check_safe(&makefile);

        let cyr_no_ext = build_upload_filename(100, 4, Some("отчёт"), "bin");
        assert_eq!(cyr_no_ext, "paste-100-4.bin");
        check_safe(&cyr_no_ext);

        let long_name = format!("{}.log", "a".repeat(80));
        let long_out = build_upload_filename(100, 5, Some(&long_name), "bin");
        assert!(long_out.ends_with(".log"), "lost extension: {long_out}");
        assert!(long_out.len() <= 80, "filename too long: {long_out}");
        check_safe(&long_out);
    }

    #[test]
    fn read_file_bytes_rejects_directories_and_empty_when_disallowed() {
        use super::clipboard::read_file_bytes;

        let dir = std::env::temp_dir().join(format!("pa-read-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(read_file_bytes(&dir, true).is_err());

        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(read_file_bytes(&empty, false).is_err());
        assert_eq!(read_file_bytes(&empty, true).unwrap(), b"");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closed_pane_attachment_ready_cleans_up_without_event() {
        use super::*;
        use crate::workspace::{AttachedFile, AttachmentPayload};

        let mut app = App::default();
        let closed = SessionKey::local("gone");
        let task = app.handle_term(TermMsg::FeedAttachmentReady {
            session: closed,
            upload_id: 99,
            result: Ok(AttachedFile {
                label: "shot.png".into(),
                payload: AttachmentPayload::NodePath("/tmp/pa-nonexistent-closed.png".into()),
                size_bytes: 128,
                is_image: true,
            }),
        });
        assert!(
            app.events.is_empty(),
            "closed pane must not push Added event"
        );
        assert!(
            task.units() >= 1,
            "closed pane local NodePath must schedule cleanup"
        );
    }

    #[test]
    fn build_clipboard_attachment_generates_unique_files_for_non_inline_and_inline_for_claude() {
        use super::clipboard::build_clipboard_attachment;
        use crate::workspace::AttachmentPayload;
        use crate::NodeId;
        use std::borrow::Cow;

        let rgba = vec![255u8; 2 * 2 * 4];
        let img = arboard::ImageData {
            width: 2,
            height: 2,
            bytes: Cow::Owned(rgba),
        };
        let node = NodeId::local();

        let a = build_clipboard_attachment(&node, &img, false).unwrap();
        let b = build_clipboard_attachment(&node, &img, false).unwrap();
        assert!(a.is_image);
        assert!(a.size_bytes > 0);
        let p1 = match a.payload {
            AttachmentPayload::NodePath(p) => p,
            other => panic!("expected node path, got {other:?}"),
        };
        let p2 = match b.payload {
            AttachmentPayload::NodePath(p) => p,
            other => panic!("expected node path, got {other:?}"),
        };
        assert_ne!(p1, p2, "consecutive pastes must not overwrite each other");
        assert!(std::path::Path::new(&p1).is_file());
        assert!(std::path::Path::new(&p2).is_file());
        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);

        let inline = build_clipboard_attachment(&node, &img, true).unwrap();
        assert_eq!(inline.label, "2×2 PNG");
        assert!(inline.is_image);
        match inline.payload {
            AttachmentPayload::Inline { media_type, base64 } => {
                assert_eq!(media_type, "image/png");
                assert!(!base64.is_empty());
            }
            other => panic!("expected inline payload, got {other:?}"),
        }
    }

    #[test]
    fn compose_text_with_lines_formats_attached_lines() {
        use super::feed_compose::compose_text_with_lines;
        use protoagent_core::feed::format_attached_line;

        let l1 = format_attached_line("/a/1.png", "1.png", 1024, true);
        let l2 = format_attached_line("/a/2.pdf", "2.pdf", 2048, false);
        assert_eq!(compose_text_with_lines("hello", &[]), "hello");
        assert_eq!(
            compose_text_with_lines("  ", &[l1.clone(), l2]),
            format!(
                "{l1}\n{}",
                format_attached_line("/a/2.pdf", "2.pdf", 2048, false)
            )
        );
        assert_eq!(
            compose_text_with_lines("look", std::slice::from_ref(&l1)),
            format!("{l1}\nlook")
        );
    }

    #[test]
    fn feed_file_dropped_attaches_files_and_tracks_uploading_and_notices() {
        use super::*;
        use crate::workspace::{AttachedFile, AttachmentPayload};
        use protoagent_core::store::Assignment;

        let mut app = App::default();
        let pk = ProjectKey::local("/proj");
        let agy_sk = pk.session("agy1");
        let claude_sk = pk.session("c1");
        app.states.insert(
            pk.clone(),
            ProjectState {
                node: NodeId::local(),
                path: "/proj".into(),
                assignments: vec![
                    Assignment {
                        id: "agy1".into(),
                        agent: "agy".into(),
                        headless: true,
                        ..Default::default()
                    },
                    Assignment {
                        id: "c1".into(),
                        agent: "claude".into(),
                        headless: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        let remote_pk = ProjectKey {
            node: NodeId::new("remote-a"),
            path: "/rproj".into(),
        };
        let remote_pty_sk = remote_pk.session("rpty");
        app.states.insert(
            remote_pk.clone(),
            ProjectState {
                node: NodeId::new("remote-a"),
                path: "/rproj".into(),
                assignments: vec![Assignment {
                    id: "rpty".into(),
                    agent: "claude".into(),
                    headless: false,
                    ..Default::default()
                }],
                ..Default::default()
            },
        );

        app.ws.open(&pk, &agy_sk, None);
        app.ws.open(&pk, &claude_sk, None);
        app.ws.open(&remote_pk, &remote_pty_sk, None);

        // Focus agy feed pane.
        let (pane, idx) = app.ws.locate(&agy_sk).unwrap();
        app.ws.activate(pane, idx);

        // Dropping a local code file inside project inserts @rel/path.
        let _ = app.handle_term(TermMsg::FileDropped(std::path::PathBuf::from(
            "/proj/src/main.rs",
        )));
        assert_eq!(app.ws.terms[&agy_sk].draft, "@src/main.rs ");
        assert!(app.ws.terms[&agy_sk].uploading.is_empty());

        // Dropping a PNG shows a pending upload chip and does NOT insert raw path text into draft.
        let task = app.handle_term(TermMsg::FileDropped(std::path::PathBuf::from(
            "/tmp/screenshot.png",
        )));
        assert!(task.units() >= 1, "image drop must run async copy task");
        assert_eq!(app.ws.terms[&agy_sk].draft, "@src/main.rs ");
        assert_eq!(app.ws.terms[&agy_sk].uploading.len(), 1);
        let upload_id = app.ws.terms[&agy_sk].uploading[0].id;
        assert_eq!(app.ws.terms[&agy_sk].uploading[0].label, "screenshot.png");

        // FeedAttachmentReady clears uploading, appends chip, and logs notice with filename + size.
        let ev_before = app.events.len();
        let attached = AttachedFile {
            label: "screenshot.png".into(),
            payload: AttachmentPayload::NodePath("/tmp/pa-nonexistent-test.png".into()),
            size_bytes: 12 * 1024,
            is_image: true,
        };
        let _ = app.handle_term(TermMsg::FeedAttachmentReady {
            session: agy_sk.clone(),
            upload_id,
            result: Ok(attached),
        });
        assert!(app.ws.terms[&agy_sk].uploading.is_empty());
        assert_eq!(app.ws.terms[&agy_sk].attachments.len(), 1);
        assert_eq!(app.ws.terms[&agy_sk].draft, "@src/main.rs ");
        assert_eq!(app.events.len(), ev_before + 1);
        assert_eq!(
            app.events.last().unwrap().text,
            "Added screenshot.png (12 KB)"
        );

        // Removing a local NodePath attachment schedules cleanup.
        let rm_task = app.handle_term(TermMsg::FeedRemoveAttachment(agy_sk.clone(), 0));
        assert!(app.ws.terms[&agy_sk].attachments.is_empty());
        assert!(
            rm_task.units() >= 1,
            "removing local NodePath attachment must schedule file cleanup"
        );

        // Claude feed pane also attaches dropped PNG and outside-project files asynchronously.
        let (pane, idx) = app.ws.locate(&claude_sk).unwrap();
        app.ws.activate(pane, idx);
        let c_task = app.handle_term(TermMsg::FileDropped(std::path::PathBuf::from(
            "/tmp/claude-shot.png",
        )));
        assert!(c_task.units() >= 1);
        assert!(app.ws.terms[&claude_sk].draft.is_empty());
        assert_eq!(app.ws.terms[&claude_sk].uploading.len(), 1);

        let f_task = app.handle_term(TermMsg::FileDropped(std::path::PathBuf::from(
            "/tmp/outside-notes.txt",
        )));
        assert!(f_task.units() >= 1);
        assert!(app.ws.terms[&claude_sk].draft.is_empty());
        assert_eq!(app.ws.terms[&claude_sk].uploading.len(), 2);

        // Remote PTY: dropping both images and non-images runs async copy/upload task.
        let (pane, idx) = app.ws.locate(&remote_pty_sk).unwrap();
        app.ws.activate(pane, idx);
        let ev_before = app.events.len();
        let r_img_task = app.handle_term(TermMsg::FileDropped(std::path::PathBuf::from(
            "/tmp/remote-shot.png",
        )));
        assert!(r_img_task.units() >= 1);
        let r_file_task = app.handle_term(TermMsg::FileDropped(std::path::PathBuf::from(
            "/tmp/notes.txt",
        )));
        assert!(r_file_task.units() >= 1);
        assert_eq!(app.events.len(), ev_before);

        // PTY PastePath reports added filename and size in events.
        let _ = app.handle_term(TermMsg::PastePath(
            remote_pty_sk.clone(),
            Ok(PastedUpload {
                paste_text: "/tmp/protoagent-paste-1000/paste-1-0-notes.txt ".into(),
                files: vec![("notes.txt".into(), 2048)],
            }),
        ));
        assert_eq!(app.events.len(), ev_before + 1);
        assert_eq!(app.events.last().unwrap().text, "Added notes.txt (2 KB)");
    }

    #[test]
    fn resume_err_persists_across_tail_end_and_exited_and_clears_on_none() {
        use super::*;

        let mut app = App::default();
        let pk = ProjectKey::local("/tmp/p");
        let sk = pk.session("s1");
        app.ws.open(&pk, &sk, None);

        let _ = app.handle_term(TermMsg::ResumeErr(
            sk.clone(),
            Some("agent session 123 is already open in another terminal".into()),
        ));
        assert_eq!(
            app.ws.terms[&sk].resume_err.as_deref(),
            Some("agent session 123 is already open in another terminal")
        );
        assert!(app
            .events
            .last()
            .is_some_and(|e| e.text.contains("resume failed: agent session 123")));

        // After a failed ensure, attach replays TailEnd (Conn::Connected) then Status (Exited):
        // neither may wipe the banner.
        let _ = app.handle_term(TermMsg::Conn(sk.clone(), Conn::Connected));
        let _ = app.handle_term(TermMsg::Conn(
            sk.clone(),
            Conn::Exited {
                status: "stopped".into(),
                code: -1,
            },
        ));
        assert!(app.ws.terms[&sk].resume_err.is_some());

        // Clearing happens explicitly once resume succeeds or the session is running again.
        let _ = app.handle_term(TermMsg::ResumeErr(sk.clone(), None));
        assert!(app.ws.terms[&sk].resume_err.is_none());
    }
}
