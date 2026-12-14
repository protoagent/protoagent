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
}

impl TermMsg {
    /// The session the user typed or answered into: a feed's draft, send, answer, pick or
    /// edit. Keys and pastes go to the focused pane (`handle_term`).
    fn feed_input(&self) -> Option<&SessionKey> {
        match self {
            TermMsg::FeedDraft(s, _)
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
            // the app's paste chord never reaches the input line: the clipboard text goes
            // into the draft instead
            if matches!(msg, TermMsg::Paste | TermMsg::CtrlV) {
                let text = arboard::Clipboard::new().and_then(|mut c| c.get_text());
                if let (Some(t), Ok(text)) = (self.ws.terms.get_mut(&k), text) {
                    t.draft.push_str(&text);
                }
            }
            return Task::none();
        }
        match msg {
            TermMsg::Output(_) => Task::none(),
            TermMsg::FeedDraft(session, s) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    t.draft = s;
                }
                Task::none()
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
                let text = std::mem::take(&mut t.draft);
                if !text.trim().is_empty() {
                    let feed = std::sync::Arc::clone(&t.shared.lock().unwrap().feed);
                    let f = feed.lock().unwrap();
                    t.queued
                        .retain(|(q, at)| !crate::views::feed::echoed(&f.feed().items, q, *at));
                    t.queued.push((text.clone(), f.feed().items.len()));
                    drop(f);
                    let line = kind.headless_user_message(&text);
                    term_cmd(&session, TermCmd::Send(line.into_bytes()));
                }
                Task::none()
            }
            TermMsg::FeedStop(session) => {
                match self.ws.terms.get_mut(&session) {
                    Some(t) if !t.stopping => t.stopping = true,
                    _ => return Task::none(),
                }
                let d = Daemon::for_node(&session.node);
                let id = session.id.clone();
                perform(
                    move || d.with_conn(|c| c.interrupt(&id)),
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
                let message = std::mem::take(&mut t.draft);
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
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if let Conn::Exited { status, code } = &c {
                        let text = format!("session {status} (code {code})");
                        t.conn = c.clone();
                        self.push_event(&text, Some(session));
                        return Task::none();
                    }
                    t.conn = c;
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

#[cfg(test)]
mod tests {
    use super::quote_path;

    #[test]
    fn quote_path_wraps_only_when_needed() {
        assert_eq!(quote_path("/a/b.png"), "/a/b.png");
        assert_eq!(quote_path("/a b/c.png"), "'/a b/c.png'");
        assert_eq!(quote_path("/it's"), "'/it'\\''s'");
    }
}
