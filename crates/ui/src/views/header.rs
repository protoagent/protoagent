use super::rail::{needs_me, tally};
use super::*;
use crate::data::SessionState;
use crate::keys_table::Action;
use components::{boxed, btn, edge, kbd, mark, semi, state_mark, surface, t, Kind, MarkKind};
use iced::widget::{button, mouse_area};
use iced::{Background, Color};
use theme::{
    CANVAS, DECOR, FG, FG_2, FG_3, H_CTL, LINE, LINE_2, MONO_SEMI, RAISED, R_M, R_S, SP2, SP3, SP4,
    T_BODY, T_META,
};

// ═══ header (docs/ui/mockup/b4.html) ═══

pub(super) fn header(app: &App) -> El<'_> {
    let toggle = |glyph: &str, on: bool, m: Msg| {
        btn(
            glyph,
            if on { Kind::Normal } else { Kind::Quiet },
            false,
            None,
            m,
        )
    };
    let brand = row![
        container(semi("p", T_META, CANVAS).font(MONO_SEMI))
            .center(20)
            .style(|_| surface(FG, FG, R_S)),
        semi("protoagent", T_BODY, FG)
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    let search = mouse_area(
        boxed(
            row![
                t(
                    if app.has_fleet() {
                        "⌕  Search sessions, projects, nodes, commands"
                    } else {
                        "⌕  Search sessions, projects, commands"
                    },
                    T_BODY,
                    FG_3
                ),
                space::horizontal(),
                kbd(&app.keys.label(Action::Search))
            ]
            .align_y(Alignment::Center),
            Color::TRANSPARENT,
            LINE,
            R_M,
        )
        .padding(Padding::from([0.0, SP2]).left(SP3))
        .height(H_CTL)
        .align_y(Alignment::Center)
        .width(400),
    )
    .interaction(iced::mouse::Interaction::Pointer)
    .on_press(Msg::Palette(PaletteMsg::Open));

    container(
        row![
            toggle(
                "◧",
                app.layout.rail_open,
                Msg::Layout(LayoutMsg::ToggleRail)
            ),
            brand,
            container(search).padding(Padding::ZERO.left(SP4)),
            space::horizontal(),
            attention(app),
            // with a fleet, one indicator for every machine; this one's trouble keeps its own
            if app.has_fleet() && app.local().ok && !app.local().stale {
                super::fleet::nodes_button(app)
            } else {
                daemon(app)
            },
            btn(
                "+ New session",
                Kind::Primary,
                false,
                None,
                // with nodes, where it runs is a choice (FLEET-DESIGN decision 9)
                if app.has_fleet() {
                    Msg::Fleet(crate::FleetMsg::NewOpen)
                } else {
                    app.new_terminal_msg()
                }
            ),
            btn(
                "↻",
                Kind::Quiet,
                false,
                None,
                Msg::Window(WindowMsg::RestartUi)
            ),
            btn(
                "⚙",
                Kind::Quiet,
                false,
                None,
                Msg::Modal(ModalMsg::OpenSettings)
            ),
            toggle(
                "◨",
                app.layout.inspector_open,
                Msg::Layout(LayoutMsg::ToggleInspector)
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    )
    .height(theme::H_HEADER)
    .padding(Padding::from([0.0, SP3]).left(SP2))
    .align_y(Alignment::Center)
    .into()
}

/// "◯ 3 waiting ◆ 1 error ■ 1 ready" + the next-needs-me key; a click opens the queue.
/// Neutral: the colour is in the marks only.
fn attention(app: &App) -> El<'_> {
    let nm = needs_me(app, &app.rail_cards());
    let mut r = row![].spacing(SP3).align_y(Alignment::Center);
    let counts = tally(&nm);
    if counts.is_empty() {
        r = r.push(t("Nothing needs you", T_BODY, FG_2));
    }
    for (s, n) in counts {
        r = r.push(
            row![
                state_mark(s),
                semi(format!("{n} {}", s.label()), T_BODY, FG)
            ]
            .spacing(theme::SP_S)
            .align_y(Alignment::Center),
        );
    }
    r = r.push(kbd(&app.keys.label(Action::NextNeedsMe)));
    button(container(r).height(Length::Fill).align_y(Alignment::Center))
        .height(H_CTL)
        .padding(Padding::from([0.0, SP2]).left(SP3))
        .style(|_, s| button::Style {
            background: Some(Background::Color(RAISED)),
            border: edge(
                if matches!(s, button::Status::Hovered) {
                    DECOR
                } else {
                    LINE_2
                },
                R_M,
            ),
            ..Default::default()
        })
        .on_press(Msg::Queue(QueueMsg::Toggle))
        .into()
}

/// Local daemon state: mark + memory (zombies when any), or why it is not running + the fix.
fn daemon(app: &App) -> El<'_> {
    let local = app.local();
    let mut r = row![].spacing(SP2).align_y(Alignment::Center);
    if !local.ok {
        r = r
            .push(state_mark(SessionState::Error))
            .push(t("daemon stopped", T_META, FG_2))
            .push(btn(
                "Start",
                Kind::Normal,
                true,
                None,
                Msg::Daemon(DaemonMsg::Start),
            ));
    } else if local.stale {
        r = r
            .push(state_mark(SessionState::Waiting))
            .push(t("daemon · old build", T_META, FG_2))
            .push(btn(
                "Restart (sessions resume)",
                Kind::Normal,
                true,
                None,
                Msg::Daemon(DaemonMsg::Restart),
            ));
    } else {
        let mut s = "daemon".to_string();
        // §4.5.6 health: daemon memory always, zombies only when there are any
        if let Some(h) = &local.home.health {
            s += &format!(" · {}", mb(h.daemon_rss_kb));
            if h.zombies > 0 {
                s += &format!(" · {} zombies", h.zombies);
            }
        }
        r = r.push(mark(MarkKind::Ok)).push(t(s, T_META, FG_2));
    }
    container(r).padding([0.0, SP2]).into()
}
