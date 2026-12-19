//! Terminal messages: daemon output, widget events, keyboard input, cursor blink.

use crate::*;

mod clipboard;
mod feed_cards;
mod feed_compose;
mod feed_control;
mod feed_strategy;
mod requests;
use clipboard::*;
use requests::*;

/// Terminal messages, `Msg::Term`; worker and widget events carry the session id.
#[derive(Debug, Clone)]
pub enum TermMsg {
    /// a program in the terminal wrote the clipboard (OSC 52), live output only
    Clipboard(String),
    /// worker appended output to TermShared — trigger redraw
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
    /// copy the current feed text selection immediately on mouse release (copy-on-select)
    FeedCopySelection(SessionKey),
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
                        if let Some(text) = cb.get_text().ok().filter(|s| !s.is_empty()) {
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
                            // Agents without `headless_images` (e.g. `agy`) only accept text
                            // content on stream-json stdin — upload/save the PNG on the session's
                            // node and paste its path into the composer instead.
                            let Some((p, a)) = self.find(&k) else {
                                return Task::none();
                            };
                            if !p.resolved_kind(a).caps().headless_images {
                                return paste_image(k, img);
                            }
                            if let (Some(t), Ok(att)) =
                                (self.ws.terms.get_mut(&k), encode_clipboard_png(&img))
                            {
                                t.attachments.push(att);
                            }
                        }
                    }
                }
                TermMsg::PastePath(_, res) => match res {
                    Ok(path) => {
                        if let Some(t) = self.ws.terms.get_mut(&k) {
                            let mut paste = String::new();
                            let cur = t.draft_editor.text();
                            if !cur.is_empty() && !cur.ends_with(' ') && !cur.ends_with('\n') {
                                paste.push(' ');
                            }
                            paste.push_str(&path);
                            paste.push(' ');
                            t.draft_editor
                                .perform(iced::widget::text_editor::Action::Edit(
                                    iced::widget::text_editor::Edit::Paste(std::sync::Arc::new(
                                        paste,
                                    )),
                                ));
                            t.draft = t.draft_editor.text();
                        }
                    }
                    Err(e) => self.push_event(&format!("image paste failed: {e}"), None),
                },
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
            TermMsg::TailEnd(session) => {
                if !self.should_ping_pong_tail_end(&session) {
                    return Task::none();
                }
                let Some(t) = self.ws.terms.get(&session) else {
                    return Task::none();
                };
                let shared = std::sync::Arc::clone(&t.shared);
                let (id, d) = (t.session.id.clone(), Daemon::for_node(&t.session.node));
                // SIGWINCH ping-pong: forces the TUI to redraw for the current size without
                // holding a pooled daemon connection across the sleep.
                perform(
                    move || {
                        let (c0, r0) = {
                            let s = shared.lock().unwrap();
                            if !s.focused {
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
            TermMsg::Widget(session, m) => self.on_term_widget(session, m),
            TermMsg::Conn(session, c) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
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
                if let Some(t) = self.ws.terms.get_mut(&session) {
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
            | TermMsg::FeedHistory(..)
            | TermMsg::FeedSend(..)) => self.handle_feed_compose(msg),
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
            | TermMsg::FeedRewindCancel(..)) => self.handle_feed_control(msg),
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
                Task::done(Msg::Window(WindowMsg::open_on(&session.node, url))),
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
    /// Skipped for headless sessions, unfocused windows/panes, and panes that do not currently
    /// own the PTY geometry.
    pub(crate) fn should_ping_pong_tail_end(&self, session: &SessionKey) -> bool {
        if self.shows_feed(session) || !self.window_focused {
            return false;
        }
        self.ws.terms.get(session).is_some_and(|t| {
            let s = t.shared.lock().unwrap();
            s.focused && s.reclaim().is_none()
        })
    }

    /// Purely derives composer model catalog and CLI defaults (`--model`, `--effort`) from
    /// `App` + `node` + resolved `AgentKind` + `Assignment` via [`feed_strategy::FeedStrategy`].
    pub(crate) fn composer_defaults_for_node(
        &self,
        node: &NodeId,
        kind: protoagent_core::agent::AgentKind,
        a: &Assignment,
    ) -> crate::views::feed::ComposerDefaults {
        let catalogs = feed_strategy::ModelCatalogs {
            node: self.launch.node_catalogs(node),
        };
        feed_strategy::for_agent(kind).composer_defaults(kind, a, catalogs)
    }

    #[cfg(test)]
    pub(crate) fn composer_defaults(&self, a: &Assignment) -> crate::views::feed::ComposerDefaults {
        self.composer_defaults_for_node(
            &NodeId::local(),
            protoagent_core::agent::AgentKind::from_name(&a.agent),
            a,
        )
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
    }
}
