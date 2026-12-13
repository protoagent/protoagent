//! Queue and peek state and messages: `QueueMsg`, `QueueUi`, `App::handle_queue`.

use super::*;

#[derive(Debug, Clone)]
pub enum QueueMsg {
    /// header button: open / close the queue
    Toggle,
    Close,
    Filter(Option<SessionState>),
    /// peek a session
    Peek(SessionKey),
    /// a run's card: project, run id
    PeekRun(ProjectKey, String),
    /// next (+1) / previous (-1) of `needs_me`, in peek
    Step(i32),
    Screen(SessionKey, Vec<ScreenLine>),
    /// an answer button: the option's key goes to the agent
    Send(String),
    Reply(String),
    /// Enter: send the reply; not waiting — open the terminal
    Submit,
    /// session, the reply text, why it was not sent
    ReplyFailed(SessionKey, String, String),
}

/// The queue / peek overlay; `overlay` changes only through `App::set_overlay`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueueUi {
    pub overlay: Overlay,
    /// queue chip: None = all
    pub filter: Option<SessionState>,
    pub reply: String,
    /// last screen of the peeked session: (id, rows)
    pub screen: (Option<SessionKey>, Vec<ScreenLine>),
    /// an answer went out on this screen; its options are spent
    pub sent: bool,
    /// the reply input got focus in this peek; later screens leave focus where the user put it
    pub reply_focused: bool,
}

impl App {
    /// A session of any project, from its node's home cards: the rail's set, loaded or not.
    pub(crate) fn session_ref(&self, s: &SessionKey) -> Option<(&HomeCard, &Assignment)> {
        self.node(&s.node).home.cards.iter().find_map(|c| {
            let a = c.assignments.iter().find(|a| a.id == s.id)?;
            (c.key().node == s.node).then_some((c, a))
        })
    }

    /// The attention set, most urgent first: (project, item, its state).
    pub(crate) fn needs_list(&self) -> Vec<(ProjectKey, NeedKey, SessionState)> {
        needs_me(self, &self.rail_cards())
            .into_iter()
            .filter_map(|(k, st)| {
                let p = match &k {
                    NeedKey::Session(s) => self.session_ref(s)?.0.key(),
                    NeedKey::Run(p, _) => p.clone(),
                };
                Some((p, k, st))
            })
            .collect()
    }

    /// A ready session looked at leaves `needs_me` until it is ready again.
    pub(crate) fn mark_seen(&mut self, s: &SessionKey) {
        let live = &self.node(&s.node).live;
        let ready = self
            .session_ref(s)
            .is_some_and(|(_, a)| live.dot_status(a) == SessionState::Ready);
        let since = state_since(live.info_of(&s.id)).to_string();
        if let Some(n) = self.nodes.get_mut(&s.node).filter(|_| ready) {
            n.seen_ready.insert(s.id.clone(), since);
        }
    }

    /// The only way the overlay changes. A peeked session is marked seen when the peek
    /// leaves it, not on opening: until then it holds its place for "next" and "N of M".
    pub(crate) fn set_overlay(&mut self, next: Overlay) {
        if let Overlay::Peek(id) = &self.queue.overlay {
            if Overlay::Peek(id.clone()) != next {
                let id = id.clone();
                self.mark_seen(&id);
                self.queue.reply.clear();
                self.queue.reply_focused = false;
            }
        }
        if next == Overlay::Closed {
            self.queue.filter = None;
        }
        self.queue.overlay = next;
    }

    /// After every update: a peeked session that is gone closes the peek (the keys must not
    /// stay in `Ctx::Peek`), a filter whose chip is gone falls back to All.
    pub(crate) fn sync_overlay(&mut self) {
        let gone = match &self.queue.overlay {
            Overlay::Peek(id) => self.session_ref(id).is_none(),
            Overlay::Run(p, id) => self
                .states
                .get(p)
                .is_none_or(|p| !p.runs.iter().any(|r| r.id == *id)),
            Overlay::Queue | Overlay::Closed => false,
        };
        if gone {
            self.set_overlay(Overlay::Closed);
        }
        if let Some(k) = self.queue.filter {
            if !self.needs_list().iter().any(|(.., st)| *st == k) {
                self.queue.filter = None;
            }
        }
    }

    /// Answer options on the peeked session's screen.
    pub(crate) fn peek_options(&self) -> Vec<(String, String)> {
        if self.queue.sent {
            return Vec::new();
        }
        let lines: Vec<String> = self
            .queue
            .screen
            .1
            .iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect())
            .collect();
        menu_options(&lines)
    }

    fn fetch_screen(session: SessionKey) -> Task<Msg> {
        let (name, d) = (session.id.clone(), crate::Daemon::for_node(&session.node));
        crate::perform(
            move || {
                d.with_conn_retry(|c| c.screen(&name, SCREEN_ROWS))
                    // an old daemon or a session it no longer holds: no screen
                    .unwrap_or_default()
            },
            move |rows| Msg::Queue(QueueMsg::Screen(session, rows)),
        )
    }

    /// Called on every tick: keeps the peeked screen fresh.
    pub(crate) fn peek_poll(&self) -> Task<Msg> {
        match &self.queue.overlay {
            Overlay::Peek(s) => Self::fetch_screen(s.clone()),
            _ => Task::none(),
        }
    }

    /// `keep`: the reply text to hand back if sending fails.
    fn send_input(session: SessionKey, data: Vec<u8>, enter: bool, keep: String) -> Task<Msg> {
        let (i, d) = (session.id.clone(), crate::Daemon::for_node(&session.node));
        crate::perform(
            move || {
                d.with_conn(|c| {
                    c.input(&i, &data)?;
                    if enter {
                        // in one read a TUI takes the Enter for a newline of pasted text
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        c.input(&i, b"\r")?;
                    }
                    Ok(String::new())
                })
            },
            move |r| match r {
                Err(e) if !keep.is_empty() => {
                    Msg::Queue(QueueMsg::ReplyFailed(session, keep, format!("{e:#}")))
                }
                r => crate::done(r, Some(session)),
            },
        )
    }

    pub(crate) fn handle_queue(&mut self, msg: QueueMsg) -> Task<Msg> {
        let peeked = match &self.queue.overlay {
            Overlay::Peek(id) => Some(id.clone()),
            _ => None,
        };
        match msg {
            QueueMsg::Toggle => {
                let queue = self.queue.overlay == Overlay::Queue;
                self.set_overlay(if queue {
                    Overlay::Closed
                } else {
                    Overlay::Queue
                });
            }
            QueueMsg::Close => self.set_overlay(Overlay::Closed),
            QueueMsg::Filter(f) => self.queue.filter = f,
            QueueMsg::Peek(s) => {
                let Some((c, _)) = self.session_ref(&s) else {
                    return Task::none();
                };
                self.selected = Some((c.key(), s.clone()));
                // the last session's menu must not answer this one
                if self.queue.screen.0.as_ref() != Some(&s) {
                    self.queue.screen = Default::default();
                }
                self.set_overlay(Overlay::Peek(s.clone()));
                return Self::fetch_screen(s);
            }
            QueueMsg::PeekRun(project, id) => {
                self.set_overlay(Overlay::Run(project, id));
                return self.run_tail_poll();
            }
            QueueMsg::Step(d) => {
                let cur = match &self.queue.overlay {
                    Overlay::Peek(s) => Some(NeedKey::Session(s.clone())),
                    Overlay::Run(p, id) => Some(NeedKey::Run(p.clone(), id.clone())),
                    Overlay::Queue | Overlay::Closed => None,
                };
                let list: Vec<_> = self
                    .needs_list()
                    .into_iter()
                    .map(|(p, k, _)| (p, k))
                    .collect();
                return match crate::app::step(&list, cur.as_ref(), d).cloned() {
                    Some((_, NeedKey::Session(s))) => self.handle_queue(QueueMsg::Peek(s)),
                    Some((_, NeedKey::Run(p, id))) => self.handle_queue(QueueMsg::PeekRun(p, id)),
                    None => Task::none(),
                };
            }
            QueueMsg::Screen(s, rows) => {
                if peeked.as_ref() == Some(&s) {
                    let waiting = (self.session_ref(&s)).is_some_and(|(_, a)| {
                        self.node(&s.node).live.dot_status(a) == SessionState::Waiting
                    });
                    self.queue.screen = (Some(s), rows);
                    self.queue.sent = false;
                    // the reply input shows only while waiting: once the agent works, it is gone
                    // with its focus, and the next free-text question takes focus again
                    // a free-text question: typing goes to the reply; a menu keeps its digit keys
                    if !waiting || !self.peek_options().is_empty() {
                        self.queue.reply_focused = false;
                    } else if !self.queue.reply_focused {
                        self.queue.reply_focused = true;
                        return iced::widget::operation::focus(REPLY_ID);
                    }
                }
            }
            QueueMsg::Reply(s) => self.queue.reply = s,
            QueueMsg::Send(key) => {
                let Some(s) = peeked else {
                    return Task::none();
                };
                let Some((_, a)) = self.session_ref(&s) else {
                    return Task::none();
                };
                let waiting = self.node(&s.node).live.dot_status(a) == SessionState::Waiting;
                if waiting && self.peek_options().iter().any(|(k, _)| *k == key) {
                    // the menu is spent until the next screen: a double press sends nothing
                    self.queue.sent = true;
                    return Self::send_input(s, key.into_bytes(), false, String::new());
                }
            }
            QueueMsg::Submit => {
                if let Overlay::Run(p, id) = &self.queue.overlay {
                    let open = Msg::View(ViewMsg::OpenRun(p.clone(), id.clone()));
                    self.set_overlay(Overlay::Closed);
                    return Task::done(open);
                }
                let Some(s) = peeked else {
                    return Task::none();
                };
                let Some((c, a)) = self.session_ref(&s) else {
                    return Task::none();
                };
                if self.node(&s.node).live.dot_status(a) != SessionState::Waiting {
                    let project = c.key();
                    return Task::done(Msg::Session(SessionMsg::OpenTerminal {
                        project,
                        session: s,
                    }));
                }
                let text = std::mem::take(&mut self.queue.reply);
                if !text.trim().is_empty() {
                    return Self::send_input(s, text.clone().into_bytes(), true, text);
                }
            }
            QueueMsg::ReplyFailed(s, text, e) => {
                if peeked.as_ref() == Some(&s) && self.queue.reply.is_empty() {
                    self.queue.reply = text;
                }
                return Task::done(Msg::Done(Err(e), Some(s)));
            }
        }
        Task::none()
    }
}
