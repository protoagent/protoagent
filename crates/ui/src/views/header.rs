use super::*;

// ═══ header ═══

pub(super) fn header(app: &App) -> El<'_> {
    let logo = row![
        w::bold("▌", 14.0, theme::BLUE),
        w::bold("protoagent", 14.0, theme::FG)
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let palette_btn = w::btn(
        row![w::t("⌕ command…", 12.0, theme::FG_FAINT),].align_y(Alignment::Center),
        B::Normal,
    )
    .width(180)
    .on_press(Msg::PaletteOpen);

    let (status, color, label): (&str, iced::Color, &str) = if !app.daemon_ok {
        ("failed", theme::RED, "no connection")
    } else if app.daemon_stale {
        ("restarting", theme::YELLOW, "old build")
    } else {
        ("running", theme::GREEN, "running")
    };
    let mut daemon = row![
        w::dot(status),
        w::t("daemon ·", 12.0, theme::FG_DIM),
        w::t(label, 12.0, color)
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    // §4.5.6 health: daemon memory always, zombies only when there are any
    if let Some(h) = app.home.health.as_ref().filter(|_| app.daemon_ok) {
        daemon = daemon.push(w::t(
            format!("· {} MB", h.daemon_rss_kb / 1024),
            12.0,
            theme::FG_FAINT,
        ));
        if h.zombies > 0 {
            daemon = daemon.push(w::t(format!("· {} zombies", h.zombies), 12.0, theme::RED));
        }
    }
    if app.daemon_stale && app.daemon_ok {
        daemon = daemon.push(
            w::btn_text("restart (sessions resume)", 11.0, B::Ghost).on_press(Msg::RestartDaemon),
        );
    } else if !app.daemon_ok {
        daemon = daemon.push(w::btn_text("start", 11.0, B::Ghost).on_press(Msg::StartDaemon));
    }

    w::bar(
        row![
            // как в Warp: переключатель боковой панели слева от логотипа
            w::btn(
                w::t(
                    "◧",
                    14.0,
                    if app.rail_open {
                        theme::BLUE
                    } else {
                        theme::FG_DIM
                    }
                ),
                B::Item {
                    active: app.rail_open
                }
            )
            .padding([2, 6])
            .on_press(Msg::ToggleRail),
            logo,
            palette_btn,
            w::btn_text("+ Terminal", 12.5, B::Primary).on_press(app.new_terminal_msg()),
            w::btn_text("Add project", 12.5, B::Normal).on_press(Msg::PickFolder),
            space::horizontal(),
            daemon,
            icon_btn("↻", "Перезапустить интерфейс", Msg::RestartUi),
            w::btn_text("⚙", 15.0, B::Ghost)
                .padding([0, 6])
                .on_press(Msg::OpenSettings),
            w::btn(
                w::t(
                    "◨",
                    14.0,
                    if app.inspector_open {
                        theme::BLUE
                    } else {
                        theme::FG_DIM
                    }
                ),
                B::Item {
                    active: app.inspector_open
                }
            )
            .padding([2, 6])
            .on_press(Msg::ToggleInspector),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
        theme::BG_DEEP,
    )
    .padding([8.0, app.density.pad()])
    .into()
}
