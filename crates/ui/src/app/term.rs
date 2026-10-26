//! Terminal messages: daemon output, widget events, keyboard input, cursor blink.

use crate::*;

impl App {
    pub(crate) fn handle_term(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::TermOutput(_) => Task::none(),
            Msg::TermTailEnd(id) => {
                let Some(t) = self.ws.terms.get(&id) else {
                    return Task::none();
                };
                let (c, r) = {
                    let s = t.shared.lock().unwrap();
                    (s.cols() as u16, s.rows() as u16)
                };
                let id = t.id.clone();
                // SIGWINCH ping-pong: TUI перерисовывается под текущий размер
                perform(
                    move || {
                        if let Ok(mut conn) = Connection::connect() {
                            let _ = conn.resize(&id, c, r.saturating_sub(1));
                            std::thread::sleep(std::time::Duration::from_millis(120));
                            let _ = conn.resize(&id, c, r);
                        }
                    },
                    |_| Msg::Noop,
                )
            }
            Msg::Term(id, m) => self.on_term_widget(id, m),
            Msg::TermConn(id, c) => {
                if let Some(t) = self.ws.terms.get_mut(&id) {
                    if let Conn::Exited { status, code } = &c {
                        let text = format!("session {status} (code {code})");
                        let id = Some(t.id.clone());
                        t.conn = c.clone();
                        self.push_event(&text, id);
                        return Task::none();
                    }
                    t.conn = c;
                }
                Task::none()
            }
            Msg::TermKey(bytes) => {
                if let Some(t) = self.ws.focused() {
                    // ввод — к живому экрану, а не к прокрученной истории; выделение снимается
                    let mut s = t.shared.lock().unwrap();
                    s.scroll_to_bottom();
                    s.clear_selection();
                    drop(s);
                    term_cmd(&t.id, TermCmd::Input(bytes));
                }
                Task::none()
            }
            Msg::TermPaste => {
                if let (Some(t), Ok(text)) = (
                    self.ws.focused(),
                    arboard::Clipboard::new().and_then(|mut c| c.get_text()),
                ) {
                    let bracketed = t
                        .shared
                        .lock()
                        .unwrap()
                        .mode()
                        .contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE);
                    term_cmd(&t.id, TermCmd::Input(paste_bytes(&text, bracketed)));
                }
                Task::none()
            }
            Msg::TermCopy => {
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
            Msg::TermSendRaw(id, bytes) => {
                term_cmd(&id, TermCmd::Input(bytes));
                Task::none()
            }
            Msg::Blink => {
                for t in self.ws.terms.values() {
                    let mut s = t.shared.lock().unwrap();
                    let on = !s.blink_on;
                    s.set_blink(on);
                }
                Task::none()
            }

            _ => Task::none(),
        }
    }

    /// События виджета терминала (мышь, ссылки, фокус).
    pub(crate) fn on_term_widget(&mut self, id: String, m: TermWidgetMsg) -> Task<Msg> {
        match m {
            TermWidgetMsg::Focus => {
                if let Some((tab, pane)) = self.ws.locate(&id) {
                    self.ws.focus(tab, pane);
                }
                Task::none()
            }
            TermWidgetMsg::Input(bytes) => {
                term_cmd(&id, TermCmd::Input(bytes));
                Task::none()
            }
            TermWidgetMsg::OpenUrl(url) => Task::done(Msg::OpenUrl(url)),
            TermWidgetMsg::Changed => Task::none(),
        }
    }
}
