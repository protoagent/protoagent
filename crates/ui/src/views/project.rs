use super::*;
use iced::widget::column;

// ═══ project ═══

/// Column widths of the live sessions table (mockup `.live .tr`):
/// dot, name over line 2, CPU · RAM, activity, actions.
fn cols() -> [Length; 5] {
    [
        Length::Fixed(10.0),
        Length::Fill,
        Length::Fixed(130.0),
        Length::Fixed(40.0),
        Length::Fixed(96.0),
    ]
}

pub(super) fn project<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let pad = app.density.pad();
    let general = p.path == data::general_path();
    let path_shown = if general {
        "~".to_string()
    } else {
        tilde(&p.path)
    };

    let crumbs = row![
        w::btn_text("Projects", 11.0, B::Link).on_press(Msg::GoHome),
        w::t(" / ", 11.0, theme::FG_FAINT),
        w::t(p.info.name.clone(), 11.0, theme::FG_DIM),
    ];
    let head = row![
        w::bold(p.info.name.clone(), 20.0, theme::FG),
        w::t(
            if p.info.description.is_empty() {
                "—".to_string()
            } else {
                p.info.description.clone()
            },
            13.0,
            theme::FG_DIM
        ),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let path =
        w::link_mono(path_shown, 12.0).on_press(Msg::CopyText(p.path.clone(), "path copied"));

    let names: Vec<String> = p.profiles.iter().map(|x| x.name.clone()).collect();
    let selected = Some(app.new_agent.clone()).filter(|a| names.contains(a));
    let newterm = w::panel(
        row![
            w::t("New session", 12.0, theme::FG_DIM),
            w::t("─", 12.0, theme::FG_FAINT),
            pick_list(names, selected, Msg::SetAgent)
                .placeholder("agent")
                .text_size(12)
                .padding([4, 6])
                .style(|_, status| pick_list::Style {
                    text_color: theme::FG,
                    placeholder_color: theme::FG_FAINT,
                    handle_color: theme::FG_DIM,
                    background: theme::BG_RAISE.into(),
                    border: iced::Border {
                        color: if matches!(status, pick_list::Status::Opened { .. }) {
                            theme::BLUE
                        } else {
                            theme::BORDER
                        },
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                }),
            icon_btn("⚙", "Настройки запуска", Msg::OpenLaunch),
            w::t("→", 12.0, theme::FG_FAINT),
            w::btn_text("Open terminal", 12.5, B::Primary).on_press(Msg::NewAdhoc {
                path: p.path.clone(),
                agent: app.new_agent.clone(),
            }),
            iced::widget::space::horizontal(),
            icon_btn("⇱", "Открыть папку", Msg::OpenUrl(p.path.clone())),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        theme::BG_RAISE,
        theme::BORDER,
        8.0,
    )
    .padding([10, 12])
    .width(Length::Fill);

    let mut col = column![crumbs, head, path, newterm].spacing(4);

    if p.assignments.is_empty() {
        col = col.push(
            container(
                column![
                    w::t("No sessions yet", 15.0, theme::FG),
                    w::t(
                        "Pick an agent above and open a terminal — your first message goes straight into the agent TUI.",
                        13.0,
                        theme::FG_DIM
                    ),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .center_x(Length::Fill)
            .padding(Padding::ZERO.top(40)),
        );
    } else {
        col = col
            .push(iced::widget::space::vertical().height(10))
            .push(table(app, p));
    }
    if !p.history.is_empty() {
        col = col.push(history(p));
    }

    w::scroll(container(col).padding(pad).width(Length::Fill))
        .height(Length::Fill)
        .into()
}

fn table<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let c = cols();
    let th = |s: &str, i: usize| {
        container(w::t(s.to_uppercase(), 10.5, theme::FG_FAINT).font(theme::MONO)).width(c[i])
    };
    let head = w::bar(
        row![
            th("", 0),
            th("Session", 1),
            th("CPU · RAM", 2),
            th("Active", 3),
            th("", 4),
        ]
        .spacing(12)
        .padding([8, 14]),
        theme::BG_DEEP,
    );
    let mut rows = Column::new().push(head).push(w::hline(theme::BORDER));
    let sel = app.inspected().map(|(_, a)| a.id.as_str());
    for (i, a) in p.assignments.iter().enumerate() {
        if i > 0 {
            rows = rows.push(w::hline(theme::BORDER_SOFT));
        }
        rows = rows.push(table_row(app, p, a, sel == Some(a.id.as_str())));
    }
    w::panel(rows, theme::BG, theme::BORDER, 10.0)
        .width(Length::Fill)
        .into()
}

/// Подпись сессии: заголовок разговора (или имя) и, у роли, её имя второй строкой.
pub(super) fn session_label(p: &ProjectState, a: &Assignment) -> (String, Option<String>) {
    let title = p
        .titles
        .get(&a.agent_session_id)
        .filter(|t| !t.is_empty())
        .cloned()
        .unwrap_or_else(|| a.name.clone());
    (title, (!a.adhoc).then(|| format!("role · {}", a.name)))
}

/// State word of line 2 and its color. The one place to swap for the shared
/// five-state helper once it lands; colors come from `theme::status_color`.
fn state_word(p: &ProjectState, a: &Assignment) -> (String, iced::Color) {
    let s = p.dot_status(a);
    let color = theme::status_color(&s);
    match p.info_of(&a.id).filter(|i| !i.waiting_since.is_empty()) {
        Some(i) => (format!("waiting {}", ago(&i.waiting_since)), color),
        None => (s, color),
    }
}

/// Compact age for the narrow Active column: "now", "5m", "3h", "2d".
fn ago(rfc: &str) -> String {
    let Some(t) = data::parse_rfc3339(rfc) else {
        return "—".into();
    };
    match (data::now_secs() - t).max(0) {
        0..=59 => "now".into(),
        d @ 60..=3599 => format!("{}m", d / 60),
        d @ 3600..=86_399 => format!("{}h", d / 3600),
        d => format!("{}d", d / 86_400),
    }
}

/// "⌥ #47 merged": the session's first PR artifact, once its GitHub status is known.
fn pr_summary<'a>(app: &App, p: &ProjectState, a: &Assignment) -> Option<El<'a>> {
    use protoagent_core::github::State;
    let x = p
        .artifacts
        .iter()
        .find(|x| x.assign == a.id && x.kind == "pr")?;
    let Some((_, Some(st))) = app.gh.get(&x.url) else {
        return None;
    };
    let (word, color) = match st.state {
        State::Open => ("open", theme::GREEN),
        State::Draft => ("draft", theme::FG_DIM),
        State::Merged => ("merged", theme::MAGENTA),
        State::Closed => ("closed", theme::RED),
    };
    Some(
        row![
            w::t(format!("⌥ #{}", st.number), 11.0, theme::FG_FAINT).font(theme::MONO),
            w::t(word, 11.0, color).font(theme::MONO),
        ]
        .spacing(4)
        .into(),
    )
}

/// Row action icon (mockup `.ib`); `hot` is the amber one for a waiting session.
fn ib<'a>(glyph: &'a str, hot: bool) -> iced::widget::Button<'a, Msg> {
    let color = if hot { theme::AMBER_T } else { theme::FG_DIM };
    let b = w::btn(
        container(w::t(glyph, 13.0, color).font(theme::MONO)).center(Length::Fill),
        B::Ghost,
    )
    .width(28)
    .height(28)
    .padding(0);
    if !hot {
        return b;
    }
    b.style(|_, st| iced::widget::button::Style {
        background: Some(theme::AMBER_B.into()),
        border: iced::Border {
            color: theme::AMBER_E,
            width: 1.0,
            radius: 7.0.into(),
        },
        ..w::button_style(B::Ghost, st)
    })
}

/// The `⋯` popover: lifecycle, pin, limits, delete.
fn row_menu<'a>(p: &ProjectState, a: &Assignment, status: &str) -> El<'a> {
    let (path, id) = (p.path.clone(), a.id.clone());
    let item = |label: &str, color: iced::Color, m: Msg| -> El<'a> {
        w::btn(
            w::t(label.to_string(), 12.5, color),
            B::Pick { active: false },
        )
        .padding([5, 10])
        .width(Length::Fill)
        .on_press(m)
        .into()
    };
    let restart = Msg::RestartAssignment {
        path: path.clone(),
        id: id.clone(),
    };
    let lifecycle = if status == "running" {
        item(
            "Stop",
            theme::FG,
            Msg::StopAssignment {
                path: path.clone(),
                id: id.clone(),
            },
        )
    } else if theme::is_failed(status) {
        item("Restart (resume)", theme::FG, restart)
    } else {
        item("Start", theme::FG, restart)
    };
    let mut c = column![lifecycle].width(180).spacing(1);
    if a.adhoc {
        c = c.push(item(
            "Pin as role…",
            theme::FG,
            Msg::ModalPin {
                path: path.clone(),
                id: id.clone(),
            },
        ));
    }
    c = c
        .push(item(
            "Set limits",
            theme::FG,
            Msg::ShowLimits {
                path: path.clone(),
                id: id.clone(),
            },
        ))
        .push(container(w::hline(theme::BORDER)).padding([3, 0]))
        .push(item(
            "Delete…",
            theme::RED,
            Msg::ModalDelete {
                path,
                id,
                name: a.name.clone(),
            },
        ));
    w::panel(c, theme::BG_RAISE, theme::BORDER, 8.0)
        .padding(4)
        .into()
}

fn table_row<'a>(app: &'a App, p: &'a ProjectState, a: &'a Assignment, selected: bool) -> El<'a> {
    let c = cols();
    let info = p.info_of(&a.id);
    let open = Msg::OpenTerminal {
        path: p.path.clone(),
        id: a.id.clone(),
    };

    // line 2: state word, subagents, agent, PR, role, branch (cut first)
    let (word, color) = state_word(p, a);
    let mut sub = row![w::t(word, 11.0, color).font(theme::MONO)]
        .spacing(8)
        .align_y(Alignment::Center);
    if let Some(i) = info.filter(|i| i.subagents_total > 0) {
        let (n, all) = (i.subagents_active, i.subagents_total);
        sub = sub.push(if n > 0 {
            hinted(
                w::t(format!("↳ {n}/{all}"), 11.0, theme::BLUE_T)
                    .font(theme::MONO)
                    .into(),
                format!("{n} of {all} subagents running"),
            )
        } else {
            hinted(
                w::t(format!("↳ {all}"), 11.0, theme::S9)
                    .font(theme::MONO)
                    .into(),
                format!("{all} subagents, all finished"),
            )
        });
    }
    sub = sub.push(agent_badge(&a.agent));
    if let Some(pr) = pr_summary(app, p, a) {
        sub = sub.push(pr);
    }
    if !a.adhoc {
        sub = sub.push(w::t(format!("◆ {}", a.name), 11.0, theme::VIOLET_T).font(theme::MONO));
    }
    if !a.branch.is_empty() {
        sub = sub.push(fit_text_font(
            format!("⎇ {}", a.branch),
            11.0,
            theme::FG_FAINT,
            theme::MONO,
        ));
    }
    let name = column![
        fit_text_font(session_label(p, a).0, 13.5, theme::FG, theme::SANS_MEDIUM),
        container(sub).width(Length::Fill).clip(true),
    ]
    .spacing(2);

    let res: El = match info.filter(|i| i.status == protoagent_protocol::Status::Running) {
        Some(i) => {
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
            column![
                row![
                    res_stat("◔", format!("{}%", i.cpu_pct), "CPU load, % of one core"),
                    res_stat("▤", mb(i.rss_kb), "RAM (RSS of process tree)"),
                ]
                .spacing(8),
                w::meter(i.cpu_pct as f32 / (100.0 * cores), theme::BLUE),
            ]
            .spacing(3)
            .into()
        }
        None => w::t("—", 12.0, theme::FG_FAINT).into(),
    };

    let active = info
        .map(|i| i.waiting_since.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            [&a.last_opened_at, &a.updated_at, &a.created_at]
                .into_iter()
                .find(|s| !s.is_empty())
                .map(String::as_str)
        })
        .map(ago)
        .unwrap_or_default();

    let status = a.effective_status(&p.daemon_status);
    let menu_open = app.row_menu.as_deref() == Some(a.id.as_str());
    let mut actions = Row::new().spacing(4).align_y(Alignment::Center);
    if info.is_some_and(|i| !i.waiting_since.is_empty()) {
        // shortcut: peek (look and reply in place) is phase C; until then it opens the terminal
        actions = actions.push(hinted(
            ib("◉", true).on_press(open.clone()).into(),
            "Peek and reply",
        ));
    }
    actions = actions
        .push(hinted(
            ib(">_", false).on_press(open.clone()).into(),
            "Open terminal",
        ))
        .push(w::popover(
            ib("⋯", false).on_press(Msg::RowMenu((!menu_open).then(|| a.id.clone()))),
            menu_open.then(|| row_menu(p, a, &status)),
            Msg::RowMenu(None),
        ));

    let select = Msg::SelectSession {
        path: p.path.clone(),
        id: a.id.clone(),
    };
    let cells = row![
        container(w::dot(&p.dot_status(a))).width(c[0]),
        container(name).width(c[1]),
        container(res).width(c[2]),
        container(w::t(active, 11.5, theme::FG_FAINT).font(theme::MONO)).width(c[3]),
        container(actions).width(c[4]).align_x(Alignment::End),
    ]
    .spacing(12)
    .padding([10, 14])
    .align_y(Alignment::Center);
    let lit = selected || menu_open;
    // buttons take their own clicks; a click elsewhere selects, a double click opens
    iced::widget::mouse_area(container(cells).style(move |_| container::Style {
        background: lit.then_some(theme::BG_ROW_HOVER.into()),
        ..Default::default()
    }))
    .on_press(select)
    .on_double_click(open)
    .interaction(iced::mouse::Interaction::Pointer)
    .into()
}

#[cfg(test)]
mod tests {
    use super::ago;

    #[test]
    fn ago_is_compact() {
        assert_eq!(ago(&protoagent_protocol::now_rfc3339()), "now");
        assert_eq!(ago("not a time"), "—");
    }
}
