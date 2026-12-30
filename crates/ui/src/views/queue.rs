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

mod state;
pub use state::*;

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
                    action: super::home::queue_row_action(v.state, project.clone(), i.clone()),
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
            &app.keys.map,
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
            let open = Msg::Pr(PrMsg::Click {
                node: session.node.clone(),
                url: s.url.clone(),
                session: Some(session.clone()),
                workdir: String::new(),
            });
            Some(super::prs::pr_row_menu(
                app,
                crate::app::PrMenuAt::Queue,
                &s.url,
                session.node.clone(),
                Some(session.clone()),
                pr_row(&p, o, open.clone(), open),
            ))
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
        hints(&app.keys.map, keys)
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
        kbd(&app.keys.map.label(Action::SendReply)),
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
                hints(&app.keys.map, &[Action::NextNeedsMe, Action::Close])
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
#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
