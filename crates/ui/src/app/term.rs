//! Terminal messages: daemon output, widget events, keyboard input, cursor blink.

use crate::*;

/// Terminal messages, `Msg::Term`; worker and widget events carry the session id.
#[derive(Debug, Clone)]
pub enum TermMsg {
    /// воркер дописал вывод в TermShared — перерисовка
    Output(SessionKey),
    TailEnd(SessionKey),
    Conn(SessionKey, Conn),
    Widget(SessionKey, TermWidgetMsg),
    Key(Vec<u8>),
    Paste,
    Copy,
    /// второй шаг отправки из редактора: Enter отдельной записью
    SendRaw(SessionKey, Vec<u8>),
}

impl App {
    pub(crate) fn handle_term(&mut self, msg: TermMsg) -> Task<Msg> {
        match msg {
            TermMsg::Output(_) => Task::none(),
            TermMsg::TailEnd(session) => {
                let Some(t) = self.ws.terms.get(&session) else {
                    return Task::none();
                };
                let (c, r) = {
                    let s = t.shared.lock().unwrap();
                    (s.cols() as u16, s.rows() as u16)
                };
                let (id, d) = (t.session.id.clone(), Daemon::for_node(&t.session.node));
                // SIGWINCH ping-pong: TUI перерисовывается под текущий размер
                perform(
                    move || {
                        if let Ok(mut conn) = d.connect() {
                            let _ = conn.resize(&id, c, r.saturating_sub(1));
                            std::thread::sleep(std::time::Duration::from_millis(120));
                            let _ = conn.resize(&id, c, r);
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
                if let (Some(t), Ok(text)) = (
                    self.ws.focused(),
                    arboard::Clipboard::new().and_then(|mut c| c.get_text()),
                ) {
                    let bracketed = t.shared.lock().unwrap().bracketed_paste();
                    term_cmd(&t.session, TermCmd::Input(paste_bytes(&text, bracketed)));
                }
                Task::none()
            }
            TermMsg::Copy => {
                let text = self
                    .ws
                    .focused()
                    .and_then(|t| t.shared.lock().unwrap().selection_text());
                match text {
                    Some(s) => {
                        let ok = arboard::Clipboard::new()
                            .and_then(|mut c| c.set_text(s))
                            .is_ok();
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
                if let Some((tab, pane)) = self.ws.locate(&session) {
                    self.ws.focus(tab, pane);
                }
                Task::none()
            }
            TermWidgetMsg::Input(bytes) => {
                term_cmd(&session, TermCmd::Input(bytes));
                Task::none()
            }
            TermWidgetMsg::OpenUrl(url) => Task::done(Msg::Window(WindowMsg::OpenUrl(url))),
            TermWidgetMsg::Changed => Task::none(),
        }
    }
}
