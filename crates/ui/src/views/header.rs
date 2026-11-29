use super::rail::{needs_me, tally};
use super::*;
use crate::data::SessionState;
use components::{
    boxed, btn, edge, icon, icon_btn, mark, semi, state_mark, surface, t, Kind, MarkKind,
    ICON_BRAND, ICON_GEAR, ICON_PANEL_L, ICON_PANEL_R, ICON_RESTART, ICON_SEARCH,
};
use iced::widget::{button, mouse_area};
use iced::{Background, Color};
use theme::{
    DECOR, FG, FG_2, FG_3, H_CTL, ICON_BTN_S, LINE, LINE_2, RAISED, R_M, SP2, SP3, SP4, T_BODY,
    T_META,
};

// ═══ header (docs/ui/mockup/b4.html) ═══

pub(super) fn header(app: &App) -> El<'_> {
    let badge: El = container(icon(ICON_BRAND, ICON_BTN_S, FG))
        .center(22)
        .style(|_| surface(RAISED, LINE_2, R_M))
        .into();
    let brand = row![badge, semi("protoagent", T_BODY, FG)]
        .spacing(SP2)
        .align_y(Alignment::Center);
    // the logo leads to Today, where the projects are
    let brand = mouse_area(brand)
        .interaction(iced::mouse::Interaction::Pointer)
        .on_press(Msg::Nav(NavMsg::Home));

    let search = mouse_area(
        boxed(
            row![
                icon(ICON_SEARCH, ICON_BTN_S, FG_3),
                t(
                    if app.has_fleet() {
                        "Search sessions, projects, nodes, commands"
                    } else {
                        "Search sessions, projects, commands"
                    },
                    T_BODY,
                    FG_3
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
            RAISED,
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

    let halted = app.halted();
    let toggle = Msg::Daemon(DaemonMsg::HaltMenu(!app.halt_menu));
    // the daemon state opens the halt popover; with a fleet, one indicator for every machine,
    // and this one's trouble keeps its own
    let status: El = if app.local().ok && !app.local().stale {
        let anchor = if app.has_fleet() {
            super::fleet::nodes_button(app, toggle)
        } else {
            daemon_button(app, toggle)
        };
        let menu = app.halt_menu.then(|| halt_menu(app));
        crate::w::popover(anchor, menu, Msg::Daemon(DaemonMsg::HaltMenu(false)))
    } else {
        daemon(app)
    };
    let new: El = if halted {
        space::horizontal().width(0).into()
    } else {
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
            },
        )
        .into()
    };

    container(
        row![
            // the panel itself shows whether it is open: the toggle stays borderless
            icon_btn(
                ICON_PANEL_L,
                Kind::Quiet,
                Msg::Layout(LayoutMsg::ToggleRail)
            ),
            brand,
            container(search).padding(Padding::ZERO.left(SP4)),
            space::horizontal(),
            attention(app),
            status,
            new,
            icon_btn(ICON_RESTART, Kind::Quiet, Msg::Window(WindowMsg::RestartUi)),
            icon_btn(ICON_GEAR, Kind::Quiet, Msg::Modal(ModalMsg::OpenSettings)),
            icon_btn(
                ICON_PANEL_R,
                Kind::Quiet,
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

/// "◯ 3 waiting ◆ 1 error ■ 1 ready"; a click opens the queue.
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

/// Local daemon state: mark + memory (zombies when any), or why it is not running. A stopped
/// daemon's Start is the banner's (one control for one action); an old build's Restart is here.
fn daemon(app: &App) -> El<'_> {
    let local = app.local();
    let mut r = row![].spacing(SP2).align_y(Alignment::Center);
    if !local.ok {
        r = r
            .push(state_mark(SessionState::Error))
            .push(t("daemon stopped", T_META, FG_2));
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

/// The daemon state as the halt popover's anchor: what `daemon` shows, or that all is stopped.
fn daemon_button(app: &App, msg: Msg) -> El<'_> {
    let inner: El = if app.halted() {
        row![
            state_mark(SessionState::Stopped),
            t("daemon · all stopped", T_META, FG_2)
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into()
    } else {
        daemon(app)
    };
    button(
        container(inner)
            .height(Length::Fill)
            .align_y(Alignment::Center),
    )
    .height(H_CTL)
    .padding(0)
    .style(|_, s| button::Style {
        background: matches!(s, button::Status::Hovered).then_some(Background::Color(theme::HOVER)),
        border: edge(Color::TRANSPARENT, R_M),
        ..Default::default()
    })
    .on_press(msg)
    .into()
}

/// The halt popover: whether work runs, and the one switch to the other mode.
fn halt_menu<'a>(app: &App) -> El<'a> {
    let running: usize = (app.nodes.values().filter(|n| n.ok))
        .map(|n| {
            (n.sessions.iter())
                .filter(|s| s.status == protoagent_protocol::Status::Running)
                .count()
        })
        .sum();
    let (title, why, action) = if app.halted() {
        (
            "All sessions stopped".to_string(),
            "Nothing starts or resumes, here or from the CLI, until you resume work.",
            btn(
                "Resume work",
                Kind::Primary,
                false,
                None,
                Msg::Daemon(DaemonMsg::Halt(false)),
            ),
        )
    } else {
        (
            format!("{running} sessions running"),
            "Stop all ends them now. Nothing starts or resumes until you resume work; conversations stay on disk.",
            btn(
                "Stop all sessions",
                Kind::Danger,
                false,
                None,
                Msg::Daemon(DaemonMsg::Halt(true)),
            ),
        )
    };
    let mut c = iced::widget::column![].spacing(SP3).width(280);
    if app.has_fleet() {
        c = c.push(
            btn(
                "Open nodes",
                Kind::Quiet,
                true,
                None,
                Msg::Fleet(crate::FleetMsg::Open(super::fleet::worst_node(app))),
            )
            .width(Length::Fill),
        );
    }
    boxed(
        c.push(semi(title, T_BODY, FG))
            .push(
                iced::widget::text(why)
                    .size(T_META)
                    .color(FG_2)
                    .wrapping(iced::widget::text::Wrapping::Word),
            )
            .push(action.width(Length::Fill)),
        RAISED,
        LINE,
        theme::R_L,
    )
    .padding(SP3)
    .into()
}
