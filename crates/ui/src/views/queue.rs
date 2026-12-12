//! Queue and peek overlays (SYSTEM.md §5): answer a session without leaving the screen.

use super::adapt::{pr_view, session_view};
use super::inspector::error::{error_block, tail_lines};
use super::rail::needs_me;
use super::*;
use crate::data::SessionState;
use crate::keys_table::{self, Action};
use crate::Overlay;
use components::{
    btn, chip, edge, gh_box, hline, icon_btn_s, id as mono, kbd, pr_row, semi, session_row, t,
    Kind, PrOpt, RowCtx, Var, ICON_TERM,
};
use iced::widget::text::{Rich, Span};
use iced::widget::{button, column, mouse_area, opaque, span, stack, text_input};
use iced::{Background, Color, Font, Task};

/// The peek reply field, focused when the question has no menu.
const REPLY_ID: &str = "peek-reply";
use protoagent_core::menu::menu_options;
use protoagent_protocol::{ScreenLine, Segment, TermColor};
use protoagent_ui_lib::model::state_since;
use protoagent_ui_lib::termw::indexed_color;
use theme::{
    DECOR, FG, FG_2, FG_3, H_CTL, LINE_2, MONO, MONO_SEMI, OVERLAY, RAISED, R_L, R_M, SANS, SCRIM,
    SP1, SP2, SP3, SP4, TERM_BG, TERM_FG, T_BODY, T_META,
};

/// Screen rows fetched: enough for a long menu; `TERM_ROWS` of them are drawn.
const SCREEN_ROWS: u16 = 40;
const TERM_ROWS: usize = 15;
const ERROR_ROWS: usize = 8;

/// `rows` without trailing blank rows, cut to the last `n`.
fn tail(rows: &[ScreenLine], n: usize) -> &[ScreenLine] {
    let end = rows
        .iter()
        .rposition(|l| l.iter().any(|s| !s.text.trim().is_empty()))
        .map_or(0, |i| i + 1);
    &rows[end.saturating_sub(n)..end]
}

fn color(c: TermColor) -> Color {
    match c {
        TermColor::Index(i) => indexed_color(i),
        TermColor::Rgb([r, g, b]) => Color::from_rgb8(r, g, b),
    }
}

/// A segment's (foreground, background); None background — the pane shows through.
fn seg_colors(s: &Segment) -> (Color, Option<Color>) {
    let fg = s.fg.map_or(TERM_FG, color);
    let bg = s.bg.map(color);
    if s.inverse {
        (bg.unwrap_or(TERM_BG), Some(fg))
    } else {
        (fg, bg)
    }
}

fn term_row<'a>(l: &ScreenLine) -> El<'a> {
    let spans: Vec<Span<'a, (), Font>> = l
        .iter()
        .map(|s| {
            let (fg, bg) = seg_colors(s);
            let sp = span(s.text.clone())
                .color(fg)
                .font(if s.bold { MONO_SEMI } else { MONO });
            match bg {
                Some(b) => sp.background(b),
                None => sp,
            }
        })
        .collect();
    let rich: Rich<'a, (), Msg> = Rich::with_spans(spans);
    rich.size(T_META)
        .line_height(iced::Pixels(18.0))
        .wrapping(iced::widget::text::Wrapping::None)
        .into()
}

fn hint<'a>(keys: &keys_table::Keymap, a: Action) -> El<'a> {
    row![kbd(&keys.label(a)), t(a.what(), T_META, FG_3)]
        .spacing(theme::SP_S)
        .align_y(Alignment::Center)
        .into()
}

fn hints<'a>(keys: &keys_table::Keymap, actions: &[Action]) -> El<'a> {
    container(
        Row::with_children(actions.iter().map(|a| hint(keys, *a)))
            .spacing(SP3)
            .wrap()
            .vertical_spacing(SP1),
    )
    .padding([SP2, SP3])
    .into()
}

fn queue_panel(app: &App) -> El<'_> {
    let all = app.needs_list();
    let mut chips = row![chip(
        "All",
        Some(all.len()),
        app.queue.filter.is_none(),
        Msg::Queue(QueueMsg::Filter(None))
    )]
    .spacing(SP1);
    for k in [
        SessionState::Waiting,
        SessionState::Error,
        SessionState::Ready,
    ] {
        let n = all.iter().filter(|(.., st)| *st == k).count();
        if n > 0 {
            let l = k.label();
            let l = l[..1].to_uppercase() + &l[1..];
            chips = chips.push(chip(
                &l,
                Some(n),
                app.queue.filter == Some(k),
                Msg::Queue(QueueMsg::Filter(Some(k))),
            ));
        }
    }
    let rows: Vec<El> = all
        .iter()
        .filter(|(.., st)| app.queue.filter.is_none_or(|f| f == *st))
        .filter_map(|(project, k, _)| {
            let i = match k {
                NeedKey::Session(i) => i,
                NeedKey::Run(_, id) => {
                    let p = app.states.get(project)?;
                    let r = p.runs.iter().find(|r| r.id == *id)?;
                    let peek = Msg::Queue(QueueMsg::PeekRun(project.clone(), id.clone()));
                    return Some(super::project::run_line(p, r, peek));
                }
            };
            let (c, a) = app.session_ref(i)?;
            let v = view_of(app, c, a);
            Some(session_row(
                &v,
                Var::Queue,
                RowCtx {
                    on: app.selected.as_ref().is_some_and(|(_, s)| s == i),
                    num: None,
                    show_num: false,
                    end: None,
                    right: None,
                    project: &c.name,
                    press: Msg::Queue(QueueMsg::Peek(i.clone())),
                    action: Msg::Noop,
                    terminal: Msg::Session(SessionMsg::OpenTerminal {
                        project: project.clone(),
                        session: i.clone(),
                    }),
                },
            ))
        })
        .collect();
    let list: El = if rows.is_empty() {
        container(t("Nothing needs you", T_BODY, FG_2))
            .padding(SP3)
            .into()
    } else if rows.len() <= 7 {
        // hug the content when few items need attention instead of stretching to 520 px
        container(Column::with_children(rows).spacing(theme::SP_XS))
            .padding(SP1)
            .into()
    } else {
        container(components::scroll(
            Column::with_children(rows).spacing(theme::SP_XS),
        ))
        .padding(SP1)
        .height(420)
        .into()
    };
    column![
        container(chips).padding([SP2, SP3]),
        hline(),
        list,
        hline(),
        hints(
            &app.keys,
            &[
                Action::OpenPeek,
                Action::NextNeedsMe,
                Action::OpenTerminal,
                Action::Close
            ]
        )
    ]
    .into()
}

fn view_of(app: &App, c: &HomeCard, a: &Assignment) -> components::SessionView {
    let key = c.key();
    let (pr, live) = (app.own_pr(&key.node, a), &app.node(&key.node).live);
    session_view(
        a,
        live.info_of(&a.id),
        live.dot_status(a),
        app.states.get(&key),
        pr.and_then(pr_view).as_ref(),
    )
}

fn answer<'a>(key: &str, label: &str) -> El<'a> {
    button(
        container(
            row![kbd(key), semi(label.to_string(), T_BODY, FG)]
                .spacing(SP2)
                .align_y(Alignment::Center),
        )
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .height(H_CTL)
    .padding([0.0, SP3])
    .style(|_, st| button::Style {
        background: Some(Background::Color(
            if matches!(st, button::Status::Hovered) {
                OVERLAY
            } else {
                RAISED
            },
        )),
        border: edge(LINE_2, R_M),
        ..Default::default()
    })
    .on_press(Msg::Queue(QueueMsg::Send(key.to_string())))
    .into()
}

fn term_pane<'a>(rows: &[ScreenLine]) -> El<'a> {
    container(Column::with_children(
        tail(rows, TERM_ROWS).iter().map(term_row),
    ))
    .padding(SP3)
    .height(280)
    .width(Length::Fill)
    .clip(true)
    .style(|_| container::Style {
        background: Some(Background::Color(TERM_BG)),
        ..Default::default()
    })
    .into()
}

fn peek_panel<'a>(app: &'a App, c: &'a HomeCard, a: &'a Assignment) -> El<'a> {
    let v = view_of(app, c, a);
    let state = v.state;
    let session = c.key().session(&a.id);
    let terminal = Msg::Session(SessionMsg::OpenTerminal {
        project: c.key(),
        session: session.clone(),
    });
    let all = app.needs_list();
    let me = NeedKey::Session(session.clone());
    let pos = match all.iter().position(|(_, k, _)| *k == me) {
        Some(i) => format!("{} of {} · {}", i + 1, all.len(), state.label()),
        None => state.label().to_string(),
    };
    let right = row![
        mono(c.name.clone(), FG_3),
        icon_btn_s(ICON_TERM, Kind::Quiet, terminal.clone())
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    let head = row![
        container(session_row(
            &v,
            Var::Header,
            RowCtx {
                on: false,
                num: None,
                show_num: false,
                end: None,
                right: Some(right.into()),
                project: &c.name,
                press: Msg::Noop,
                action: Msg::Noop,
                terminal: terminal.clone(),
            }
        ))
        .width(Length::Fill),
        t(pos, T_META, FG_2)
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);

    let screen: &[ScreenLine] = if app.queue.screen.0.as_ref() == Some(&session) {
        &app.queue.screen.1
    } else {
        &[]
    };
    let prs: Vec<El<'a>> = app
        .session_prs(&session.node, a)
        .into_iter()
        .filter_map(|s| {
            let p = pr_view(s)?;
            let o = PrOpt {
                diff: true,
                ..Default::default()
            };
            // shortcut: PR actions open GitHub, as in the inspector; Merge lands with stage 14
            let open = Msg::Window(WindowMsg::OpenUrl(s.url.clone()));
            Some(pr_row(&p, o, open.clone(), open))
        })
        .collect();
    let leave = [Action::NextNeedsMe, Action::OpenTerminal, Action::Close];
    let (body, keys): (El<'a>, &[Action]) = match state {
        SessionState::Waiting => {
            let answers = app
                .peek_options()
                .iter()
                .map(|(k, l)| answer(k, l))
                .collect::<Vec<_>>();
            let has_answers = !answers.is_empty();
            let can_send = !app.queue.reply.trim().is_empty();
            let reply = row![
                text_input("Type a reply", &app.queue.reply)
                    .id(REPLY_ID)
                    .on_input(|x| Msg::Queue(QueueMsg::Reply(x)))
                    .on_submit(Msg::Queue(QueueMsg::Submit))
                    .size(T_BODY)
                    .padding([theme::SP_S, SP3])
                    .font(SANS)
                    // the standard field without its focus line, with the DECOR selection
                    .style(|_, _| text_input::Style {
                        selection: DECOR,
                        ..components::input_style(text_input::Status::Active)
                    }),
                btn(
                    "Send",
                    Kind::Primary,
                    false,
                    None,
                    if can_send {
                        Msg::Queue(QueueMsg::Submit)
                    } else {
                        Msg::Noop
                    }
                )
            ]
            .spacing(SP2);
            (
                column![
                    term_pane(screen),
                    column![Row::with_children(answers).spacing(SP2).wrap(), reply]
                        .spacing(SP3)
                        .padding([SP3, SP4])
                ]
                .into(),
                if has_answers {
                    &[
                        Action::PickAnswer,
                        Action::SendReply,
                        Action::NextNeedsMe,
                        Action::Close,
                    ]
                } else {
                    &[Action::SendReply, Action::NextNeedsMe, Action::Close]
                },
            )
        }
        SessionState::Error => (
            container(error_block(
                &c.key(),
                app.states.get(&c.key()).map_or(&[], |p| &p.profiles),
                a,
                v.name.clone(),
                v.why.clone(),
                tail_lines(tail(screen, ERROR_ROWS).to_vec()),
                terminal,
            ))
            .padding([SP3, SP4])
            .into(),
            &leave,
        ),
        SessionState::Ready if !prs.is_empty() => (
            container(gh_box(None, prs)).padding([SP3, SP4]).into(),
            &leave,
        ),
        // answered meanwhile, or peeked while running: the screen is all there is
        _ => (term_pane(screen), &leave),
    };
    column![
        container(head).padding([0.0, SP4]),
        hline(),
        body,
        hline(),
        hints(&app.keys, keys)
    ]
    .into()
}

/// A run's card: where it stands, what its step needs (the run screen's panel); Enter opens
/// the run.
fn run_panel<'a>(app: &'a App, project: &ProjectKey, id: &str) -> Option<El<'a>> {
    let p = app.states.get(project)?;
    let r = p.runs.iter().find(|r| r.id == id)?;
    let all = app.needs_list();
    let me = NeedKey::Run(project.clone(), id.to_string());
    let pos = match all.iter().position(|(_, k, _)| *k == me) {
        Some(i) => format!("{} of {}", i + 1, all.len()),
        None => String::new(),
    };
    let open = Msg::View(ViewMsg::OpenRun(project.clone(), id.to_string()));
    let head = row![
        container(super::project::run_line(p, r, open)).width(Length::Fill),
        t(pos, T_META, FG_2)
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    let nodes = protoagent_ui_lib::pipeline_view::nodes(r, data::now_secs());
    let enter = row![
        kbd(&app.keys.label(Action::SendReply)),
        t("open the run", T_META, FG_3)
    ]
    .spacing(theme::SP_S)
    .align_y(Alignment::Center);
    Some(
        column![
            container(head).padding([0.0, SP4]),
            hline(),
            container(super::run::panel(app, p, r, &nodes, None, true)).padding([SP3, SP4]),
            hline(),
            row![
                container(enter).padding(Padding::ZERO.left(SP3)),
                hints(&app.keys, &[Action::NextNeedsMe, Action::Close])
            ]
            .align_y(Alignment::Center)
        ]
        .into(),
    )
}

/// The open overlay as a layer over the shell.
pub fn overlay(app: &App) -> Option<El<'_>> {
    let (panel, top, width, right): (El, f32, f32, Option<f32>) = match &app.queue.overlay {
        Overlay::Closed => return None,
        Overlay::Queue => (queue_panel(app), 44.0, 460.0, Some(220.0)),
        Overlay::Peek(id) => {
            // a session gone between updates: `sync_overlay` closes the peek
            let (c, a) = app.session_ref(id)?;
            (peek_panel(app, c, a), 88.0, 800.0, None)
        }
        // a run deleted between updates: `sync_overlay` closes the card
        Overlay::Run(project, id) => (run_panel(app, project, id)?, 88.0, 800.0, None),
    };
    let panel = container(panel).width(width).style(|_| container::Style {
        background: Some(Background::Color(OVERLAY)),
        border: edge(LINE_2, R_L),
        shadow: iced::Shadow {
            color: Color {
                a: 0.55,
                ..Color::BLACK
            },
            offset: iced::Vector::new(0.0, 16.0),
            blur_radius: 40.0,
        },
        ..Default::default()
    });
    let pad = Padding::ZERO.top(top);
    let placed = match right {
        Some(r) => container(opaque(panel))
            .padding(pad.right(r))
            .align_x(Alignment::End),
        None => container(opaque(panel)).padding(pad).center_x(Length::Fill),
    };
    let scrim = mouse_area(
        container(space::horizontal())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(SCRIM)),
                ..Default::default()
            }),
    )
    .on_press(Msg::Queue(QueueMsg::Close));
    Some(stack![scrim, placed.width(Length::Fill).height(Length::Fill)].into())
}

/// Queue and peek messages, `Msg::Queue`.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::ProjectState;
    use protoagent_protocol::SessionInfo;

    fn line(s: &str) -> ScreenLine {
        vec![Segment {
            text: s.into(),
            ..Default::default()
        }]
    }

    #[test]
    fn tail_drops_trailing_blanks_and_keeps_the_last_rows() {
        let rows = [
            line("a"),
            line("  "),
            line("b"),
            line("c"),
            line(" "),
            vec![],
        ];
        assert_eq!(tail(&rows, 2), &[line("b"), line("c")]);
        assert_eq!(tail(&rows, 10).len(), 4);
        assert!(tail(&[line(" ")], 3).is_empty());
    }

    #[test]
    fn inverse_swaps_colours_with_defaults() {
        let plain = Segment::default();
        assert_eq!(seg_colors(&plain), (TERM_FG, None));
        let inv = Segment {
            inverse: true,
            ..Default::default()
        };
        assert_eq!(seg_colors(&inv), (TERM_BG, Some(TERM_FG)));
    }

    fn app(ready: &[&str]) -> App {
        let card = HomeCard {
            path: "/p".into(),
            assignments: ready
                .iter()
                .map(|id| Assignment {
                    id: id.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let mut app = App::default();
        app.local_node().home.cards = vec![card];
        app.local_node().live = ProjectState {
            daemon_status: ready
                .iter()
                .map(|id| SessionInfo {
                    name: id.to_string(),
                    status: protoagent_protocol::Status::Running,
                    idle: true,
                    ..Default::default()
                })
                .collect::<Vec<_>>()
                .into(),
            review: ready.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        app
    }

    #[test]
    fn stepping_keeps_order_and_marks_ready_seen_on_leaving() {
        let mut app = app(&["a", "b", "c"]);
        let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
        assert_eq!(app.needs_list().len(), 3, "still in the set while viewed");
        let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("b")));
        assert!(app.local_node().seen_ready.contains_key("a"));
        assert_eq!(
            app.selected,
            Some((ProjectKey::local("/p"), SessionKey::local("b")))
        );
        let _ = app.handle_queue(QueueMsg::Close);
        assert_eq!(app.queue.overlay, Overlay::Closed);
        assert_eq!(app.needs_list().len(), 1);
    }

    /// Session "a" waits on a two-option menu, peeked.
    fn waiting() -> App {
        let mut app = app(&["a"]);
        std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0].idle = false;
        std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0].waiting_since =
            "2026-10-27T10:00:00Z".into();
        app.local_node().live.review.clear();
        let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
        let rows = vec![line("Proceed?"), line("❯ 1. Yes"), line("  2. No")];
        let _ = app.handle_queue(QueueMsg::Screen(SessionKey::local("a"), rows));
        app
    }

    #[test]
    fn reply_takes_focus_once_per_question() {
        let mut app = waiting();
        let a = SessionKey::local("a");
        let screen = |app: &mut App, rows: Vec<ScreenLine>| {
            app.handle_queue(QueueMsg::Screen(a.clone(), rows)).units()
        };
        let free = || vec![line("What should the title be?")];
        assert_eq!(
            screen(&mut app, free()),
            1,
            "a free-text question focuses the reply"
        );
        assert_eq!(
            screen(&mut app, free()),
            0,
            "the next poll leaves focus alone"
        );
        let menu = vec![line("Proceed?"), line("❯ 1. Yes"), line("  2. No")];
        assert_eq!(screen(&mut app, menu), 0, "a menu keeps its digit keys");
        assert_eq!(
            screen(&mut app, free()),
            1,
            "a new question after the menu focuses again"
        );
        // answered: the agent works (the input is gone), then asks again
        let since = std::mem::take(
            &mut std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0]
                .waiting_since,
        );
        assert_eq!(screen(&mut app, free()), 0, "working: no reply input");
        std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0].waiting_since = since;
        assert_eq!(
            screen(&mut app, free()),
            1,
            "a second free-text question in a row focuses again"
        );
        let _ = app.handle_queue(QueueMsg::Close);
        let _ = app.handle_queue(QueueMsg::Peek(a.clone()));
        assert_eq!(screen(&mut app, free()), 1, "a reopened peek focuses again");
    }

    #[test]
    fn an_answer_goes_once_and_only_to_a_waiting_session() {
        let mut app = waiting();
        assert_eq!(app.peek_options().len(), 2);
        let screen = app.queue.screen.1.clone();
        let _ = app.handle_queue(QueueMsg::Send("1".into()));
        assert!(app.queue.sent && app.peek_options().is_empty());
        assert_eq!(app.queue.screen.1, screen, "the screen stays on view");
        let _ = app.handle_queue(QueueMsg::Screen(SessionKey::local("a"), screen));
        assert!(!app.queue.sent, "a fresh screen brings the options back");

        std::sync::Arc::make_mut(&mut app.local_node().live.daemon_status)[0]
            .waiting_since
            .clear();
        let _ = app.handle_queue(QueueMsg::Send("1".into()));
        assert!(!app.queue.sent, "not waiting: nothing sent");
    }

    #[test]
    fn failed_reply_comes_back_unless_retyped() {
        let mut app = waiting();
        let failed = |s: &str| QueueMsg::ReplyFailed(SessionKey::local("a"), s.into(), "e".into());
        let _ = app.handle_queue(failed("hello"));
        assert_eq!(app.queue.reply, "hello");
        app.queue.reply = "newer".into();
        let _ = app.handle_queue(failed("hello"));
        assert_eq!(app.queue.reply, "newer");
    }

    #[test]
    fn gone_session_closes_the_peek() {
        let mut app = app(&["a"]);
        let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
        app.sync_overlay();
        assert_eq!(app.queue.overlay, Overlay::Peek(SessionKey::local("a")));
        app.local_node().home.cards.clear();
        app.sync_overlay();
        assert_eq!(app.queue.overlay, Overlay::Closed);
    }

    /// A run at a gate: in the set before a ready session, Ctrl ⇧ J reaches its card, Enter
    /// leaves the card for the run screen; a deleted run closes its card.
    #[test]
    fn a_gate_run_is_a_card_of_the_queue() {
        let mut app = app(&["a"]);
        let p = ProjectKey::local("/p");
        let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-step-gate.json"
        ))
        .expect("fixture");
        run.id = "r1".into();
        let mut state = ProjectState {
            path: "/p".into(),
            ..Default::default()
        };
        state.runs.push(run);
        app.states.insert(p.clone(), state);
        let card = Overlay::Run(p.clone(), "r1".into());
        assert_eq!(app.needs_list()[0].2, SessionState::Waiting);
        let _ = app.handle_queue(QueueMsg::Step(1));
        assert_eq!(app.queue.overlay, card);
        let _ = app.handle_queue(QueueMsg::Step(1));
        assert_eq!(app.queue.overlay, Overlay::Peek(SessionKey::local("a")));
        let _ = app.handle_queue(QueueMsg::Step(-1));
        assert_eq!(app.queue.overlay, card);
        let _ = app.handle_queue(QueueMsg::Submit);
        assert_eq!(app.queue.overlay, Overlay::Closed);
        let _ = app.handle_queue(QueueMsg::PeekRun(p.clone(), "r1".into()));
        app.states.get_mut(&p).expect("loaded").runs.clear();
        app.sync_overlay();
        assert_eq!(app.queue.overlay, Overlay::Closed);
    }

    /// The step session of a shown run is gone: its empty tail is asked `TAIL_TRIES` times,
    /// not on every tick (#374).
    #[test]
    fn a_gone_step_session_tail_is_asked_a_few_times() {
        let mut app = app(&["a"]);
        let p = ProjectKey::local("/p");
        let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-step-failed.json"
        ))
        .expect("fixture");
        run.id = "r1".into();
        let mut state = ProjectState {
            path: "/p".into(),
            ..Default::default()
        };
        state.runs.push(run);
        app.states.insert(p.clone(), state);
        app.queue.overlay = Overlay::Run(p, "r1".into());
        for _ in 0..10 {
            let _ = app.run_tail_poll();
        }
        assert_eq!(
            app.runs.tail_tries,
            crate::views::inspector::error::TAIL_TRIES
        );
    }

    #[test]
    fn queue_filter_resets_with_its_chip_and_on_close() {
        let mut app = app(&["a"]);
        let _ = app.handle_queue(QueueMsg::Toggle);
        let _ = app.handle_queue(QueueMsg::Filter(Some(SessionState::Ready)));
        app.sync_overlay();
        assert_eq!(app.queue.filter, Some(SessionState::Ready));
        let _ = app.handle_queue(QueueMsg::Filter(Some(SessionState::Error)));
        app.sync_overlay();
        assert_eq!(app.queue.filter, None, "no chip for Error");
        let _ = app.handle_queue(QueueMsg::Filter(Some(SessionState::Ready)));
        let _ = app.handle_queue(QueueMsg::Close);
        assert_eq!(app.queue.filter, None);
    }

    #[test]
    fn stale_screen_is_dropped_and_options_come_from_the_screen() {
        let mut app = app(&["a"]);
        let _ = app.handle_queue(QueueMsg::Peek(SessionKey::local("a")));
        let _ = app.handle_queue(QueueMsg::Screen(
            SessionKey::local("gone"),
            vec![line("1. Yes")],
        ));
        assert!(app.peek_options().is_empty());
        let rows = vec![line("Proceed?"), line("❯ 1. Yes"), line("  2. No")];
        let _ = app.handle_queue(QueueMsg::Screen(SessionKey::local("a"), rows));
        assert_eq!(app.peek_options().len(), 2);
    }

    /// The queue's own messages change `App::queue` alone: not the selection, the screen or
    /// ui.json. (Peek also selects the session and marks the last one seen, by design.)
    #[test]
    fn queue_msgs_touch_only_the_queue_state() {
        use QueueMsg::*;
        type Change = fn(&mut QueueUi);
        let ready = || Filter(Some(SessionState::Ready));
        let cases: [(Vec<QueueMsg>, Change); 5] = [
            (vec![Toggle], |q| q.overlay = Overlay::Queue),
            (vec![Toggle, Toggle], |_| {}),
            (vec![Toggle, ready()], |q| {
                q.overlay = Overlay::Queue;
                q.filter = Some(SessionState::Ready)
            }),
            (vec![Toggle, ready(), Close], |_| {}),
            (vec![Reply("hi".into())], |q| q.reply = "hi".into()),
        ];
        for (msgs, change) in cases {
            let mut app = app(&["a"]);
            // `update` copies the GitHub review set into `live`: keep "a" ready
            let n = app.local_node();
            n.gh.review = n.live.review.clone();
            let (before, screen) = (app.ui_state(), app.screen.clone());
            let mut want = app.queue.clone();
            change(&mut want);
            for m in &msgs {
                let _ = app.update(Msg::Queue(m.clone()));
            }
            assert_eq!(app.queue, want, "{msgs:?}");
            assert_eq!(app.selected, None, "{msgs:?}");
            assert_eq!(app.screen, screen, "{msgs:?}");
            assert_eq!(app.ui_state(), before, "{msgs:?}");
        }
    }
}
