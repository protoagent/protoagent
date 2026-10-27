use super::*;
use iced::widget::{button, column, mouse_area, Stack};
use iced::{border, Background, Color};
use protoagent_core::github;

// ═══ rail: one tree, project → its sessions (docs/ui/mockup/b2.html) ═══

pub(super) fn rail(app: &App) -> El<'_> {
    let cards = app.rail_cards();
    let current = app
        .current_project_path()
        .or_else(|| app.selected.as_ref().map(|(p, _)| p.clone()));
    // the session the rail highlights: the focused pane in the terminal, else the selection
    let active_id = match app.screen {
        Screen::Terminal => app.ws.focused_id(),
        _ => app.selected.as_ref().map(|(_, id)| id.as_str()),
    };

    let mut tree = Column::new().spacing(2).padding([0, 8]);
    // numbers run through collapsed projects too: same as `data::flat_sessions`
    let mut n = 0usize;
    for c in &cards {
        let open = !app.collapsed.contains(&c.path);
        let sessions = data::ordered(&c.assignments, app.order.get(&c.path));
        let mut group = Column::new().spacing(1).push(project_header(
            app,
            c,
            open,
            current.as_deref() == Some(&c.path),
        ));
        for a in sessions {
            if open {
                let active = active_id == Some(a.id.as_str())
                    || app.sess_drag.as_deref() == Some(a.id.as_str());
                group = group.push(session_row(app, c, a, n, active));
            }
            n += 1;
        }
        if open && c.assignments.is_empty() {
            group = group.push(
                container(w::t("no sessions · + to start one", 12.0, theme::FG_FAINT))
                    .padding(Padding::from([4, 8]).left(34).bottom(6)),
            );
        }
        if open && current.as_deref() == Some(&c.path) {
            group = live_elsewhere(app, &c.path, group);
        }
        tree = tree.push(group.padding(Padding::ZERO.bottom(6)));
    }

    let head = row![
        w::h4("Workspace"),
        space::horizontal(),
        w::btn_text("+", 13.0, B::Ghost)
            .padding([1, 8])
            .on_press(Msg::PickFolder),
    ]
    .align_y(Alignment::Center)
    .padding(Padding::from([10, 18]).right(10).bottom(4));
    let foot = row![
        w::dot("running"),
        w::t(
            format!("local · {} running", app.home.running()),
            12.0,
            theme::FG_FAINT
        ),
        space::horizontal(),
        w::kbd("Alt ↑↓"),
        w::kbd("Ctrl 1–9"),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .padding([10, 18]);

    container(column![
        head,
        w::scroll(tree).height(Length::Fill),
        w::hline(theme::BORDER),
        foot,
    ])
    .width(app.rail_w)
    .height(Length::Fill)
    .style(|_| container::Style {
        background: Some(theme::BG_DEEP.into()),
        ..Default::default()
    })
    .into()
}

/// Rounded row background: `on` (selected) beats hover.
fn row_bg(on: bool, hover: bool) -> container::Style {
    container::Style {
        background: (on || hover).then_some(Background::Color(if on {
            theme::S4
        } else {
            theme::S3
        })),
        border: border::rounded(6),
        ..Default::default()
    }
}

/// A bare glyph button for header controls; `shown` false keeps its width but hides it.
fn glyph<'a>(s: &str, size: f32, color: Color, shown: bool, m: Msg) -> El<'a> {
    let color = if shown { color } else { Color::TRANSPARENT };
    button(w::t(s, size, color))
        .padding([0, 3])
        .style(move |_, st| button::Style {
            background: (shown && matches!(st, button::Status::Hovered))
                .then_some(Background::Color(theme::S5)),
            border: border::rounded(4),
            ..Default::default()
        })
        .on_press(m)
        .into()
}

/// Project header: grip, chevron, ★, name, waiting counter, count when folded, + on hover.
fn project_header<'a>(app: &App, c: &'a HomeCard, open: bool, current: bool) -> El<'a> {
    let hover = app.proj_hover.as_deref() == Some(&c.path);
    let pinned = app.pinned.contains(&c.path);
    let waiting = c
        .assignments
        .iter()
        .filter(|a| info(app, &a.id).is_some_and(|i| !i.waiting_since.is_empty()))
        .count();
    let mut cnt = Row::new().spacing(5).align_y(Alignment::Center);
    if waiting > 0 {
        cnt = cnt.push(
            container(
                w::t(waiting.to_string(), 11.0, theme::AMBER_B)
                    .font(theme::MONO)
                    .line_height(iced::Pixels(16.0)),
            )
            .padding([0, 6])
            .style(|_| container::Style {
                background: Some(Background::Color(theme::AMBER_9)),
                border: border::rounded(999),
                ..Default::default()
            }),
        );
    }
    if !open && c.total > 0 {
        cnt = cnt.push(w::t(c.total.to_string(), 11.0, theme::FG_FAINT).font(theme::MONO));
    }
    let r = row![
        container(w::t(
            "⋮⋮",
            11.0,
            if hover { theme::S7 } else { Color::TRANSPARENT }
        ))
        .width(12),
        glyph(
            if open { "▾" } else { "▸" },
            11.0,
            theme::S8,
            true,
            Msg::ToggleProject(c.path.clone())
        ),
    ]
    .spacing(4)
    .align_y(Alignment::Center);
    // ★ only when pinned (no empty slot before the name); ☆ to pin shows on hover, at the end
    let star = |shown| {
        glyph(
            if pinned { "★" } else { "☆" },
            11.0,
            if pinned { theme::AMBER_9 } else { theme::S8 },
            shown,
            Msg::PinProject(c.path.clone()),
        )
    };
    let r = if pinned { r.push(star(true)) } else { r };
    let r = r
        .push(fit_text_font(
            c.name.clone(),
            12.0,
            if current { theme::FG } else { theme::FG_DIM },
            theme::SANS_SEMI,
        ))
        .push(cnt)
        .push(star(hover && !pinned))
        .push(glyph(
            "+",
            13.0,
            theme::S8,
            hover,
            Msg::NewAdhoc {
                path: c.path.clone(),
                agent: app.new_agent.clone(),
            },
        ));
    let dragging = app.proj_drag.is_some();
    let head = mouse_area(
        container(r)
            .height(30)
            .padding(Padding::from([0, 6]).left(2))
            .align_y(Alignment::Center)
            .style(move |_| row_bg(false, hover)),
    )
    .interaction(if dragging {
        iced::mouse::Interaction::Grabbing
    } else {
        iced::mouse::Interaction::Pointer
    })
    .on_press(Msg::ProjPress(c.path.clone()))
    .on_release(Msg::ProjRelease(c.path.clone()))
    .on_enter(Msg::ProjEnter(c.path.clone()))
    .on_exit(Msg::ProjExit(c.path.clone()));
    // insertion line: the dragged project lands before this one
    let drop = app.proj_drop.as_deref() == Some(&c.path);
    column![
        container(space::horizontal())
            .height(2)
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: drop.then_some(Background::Color(theme::BLUE)),
                ..Default::default()
            }),
        head,
    ]
    .into()
}

fn info<'a>(app: &'a App, id: &str) -> Option<&'a protoagent_protocol::SessionInfo> {
    app.sessions.iter().find(|i| i.name == id)
}

/// "45s" / "4m" / "2h" / "3d": how long a session has been waiting.
fn waited(since: &str) -> String {
    let d = data::parse_rfc3339(since).map_or(0, |t| (data::now_secs() - t).max(0));
    match d {
        0..=59 => format!("{d}s"),
        60..=3599 => format!("{}m", d / 60),
        3600..=86_399 => format!("{}h", d / 3600),
        _ => format!("{}d", d / 86_400),
    }
}

/// Session row: dot, name, one signal (waiting time or `exit N`) or its Ctrl number;
/// a second line only when there are subagents, a PR or a role.
fn session_row<'a>(app: &'a App, c: &'a HomeCard, a: &'a Assignment, n: usize, on: bool) -> El<'a> {
    let status = app.live.dot_status(a);
    let i = info(app, &a.id);
    let title = match app.states.get(&c.path) {
        Some(p) => session_label(p, a).0,
        None => a.name.clone(),
    };
    let signal: El = if app.ctrl_held && n < 10 {
        w::kbd(&((n + 1) % 10).to_string())
    } else {
        match i {
            Some(i) if !i.waiting_since.is_empty() => {
                w::t(waited(&i.waiting_since), 11.0, theme::AMBER_T)
                    .font(theme::MONO)
                    .into()
            }
            Some(i) if i.exit_code != 0 && i.status != protoagent_protocol::Status::Running => {
                w::t(format!("exit {}", i.exit_code), 11.0, theme::RED_T)
                    .font(theme::MONO)
                    .into()
            }
            _ => space::horizontal().width(0).into(),
        }
    };
    let mut body = column![row![
        w::dot(status),
        fit_text_font(title, 13.0, theme::FG, theme::SANS_MEDIUM),
        signal,
    ]
    .spacing(10)
    .align_y(Alignment::Center)]
    .spacing(1);
    let meta = meta_line(app, c, a, i);
    if !meta.is_empty() {
        body = body.push(
            Row::with_children(meta)
                .spacing(9)
                .align_y(Alignment::Center)
                .padding(Padding::ZERO.left(18)),
        );
    }
    let hover = app.sess_hover.as_deref() == Some(a.id.as_str());
    let item = container(body)
        .width(Length::Fill)
        .padding(Padding::from([6, 8]).left(22))
        .style(move |_| row_bg(on, hover));
    // tree line at x = 10 over the row (the Stack takes the row's height)
    let line = container(w::vline(theme::S5))
        .padding(Padding::ZERO.left(10))
        .height(Length::Fill);
    mouse_area(Stack::with_children([item.into(), line.into()]))
        .interaction(if app.sess_drag.is_some() {
            iced::mouse::Interaction::Grabbing
        } else {
            iced::mouse::Interaction::Pointer
        })
        .on_press(Msg::SessPress(a.id.clone()))
        .on_enter(Msg::SessEnter {
            path: c.path.clone(),
            id: a.id.clone(),
        })
        .on_exit(Msg::SessExit(a.id.clone()))
        .on_release(Msg::SessRelease {
            path: c.path.clone(),
            id: a.id.clone(),
        })
        .into()
}

/// Second rail line: subagents, PR state in words, failing CI, role.
fn meta_line<'a>(
    app: &App,
    c: &HomeCard,
    a: &Assignment,
    i: Option<&protoagent_protocol::SessionInfo>,
) -> Vec<El<'a>> {
    let mono =
        |s: String, color: Color| -> El<'a> { w::t(s, 11.0, color).font(theme::MONO).into() };
    let mut r: Vec<El> = Vec::new();
    if let Some(i) = i.filter(|i| i.subagents_total > 0) {
        r.push(if i.subagents_active > 0 {
            mono(
                format!("↳ {}/{}", i.subagents_active, i.subagents_total),
                theme::BLUE_T,
            )
        } else {
            mono(format!("↳ {}", i.subagents_total), theme::S9)
        });
    }
    // shortcut: only PR statuses already in `App::gh` (fetched for the inspected session);
    // upgrade with the phase C gh cache that keeps every session's PRs fresh
    let prs: Vec<(&str, &github::Status)> = app
        .states
        .get(&c.path)
        .map(|p| {
            p.artifacts
                .iter()
                .filter(|x| x.assign == a.id && x.kind == "pr")
                .filter_map(|x| Some((x.url.as_str(), app.gh.get(&x.url)?.1.as_ref()?.as_ref()?)))
                .collect()
        })
        .unwrap_or_default();
    let classes: Vec<github::Class> = prs
        .iter()
        .map(|(_, st)| github::classify(st, "", &a.branch, &a.created_at))
        .collect();
    let own: Vec<usize> = (0..classes.len())
        .filter(|&k| classes[k].relation == github::Relation::Authored)
        .collect();
    let counts = github::summarize(&classes).counts;
    let count = |g| counts.get(&g).copied().unwrap_or(0);
    if let [k] = own[..] {
        use github::Group as G;
        let (word, color) = match classes[k].group {
            G::Merged => ("merged", theme::VIOLET_T),
            G::Approved => ("approved", theme::GREEN_T),
            G::ChangesRequested => ("changes", theme::RED_T),
            G::Draft => ("draft", theme::S8),
            G::Closed => ("closed", theme::S8),
            G::CiFailing | G::InReview => ("in review", theme::S8),
        };
        let num = prs[k].0.rsplit('/').next().unwrap_or_default();
        r.push(
            row![
                mono(format!("⌥ #{num}"), theme::S8),
                mono(word.into(), color)
            ]
            .spacing(5)
            .into(),
        );
    } else if own.len() > 1 {
        let merged = count(github::Group::Merged);
        let open = own.len() - merged - count(github::Group::Closed);
        r.push(match (open, merged) {
            (0, m) => mono(format!("⌥ {m} merged"), theme::VIOLET_T),
            (o, 0) => mono(format!("⌥ {o} open"), theme::S8),
            (o, m) => mono(format!("⌥ {o} open · {m} merged"), theme::S8),
        });
    }
    if count(github::Group::CiFailing) > 0 {
        r.push(mono("✕ CI".into(), theme::RED_T));
    }
    if !a.adhoc {
        r.push(
            w::t(format!("◆ {}", a.name), 10.5, theme::VIOLET_T)
                .font(theme::MONO)
                .into(),
        );
    }
    r
}

/// Conversations of this folder live in other apps (Warp, VS Code…), under its sessions.
fn live_elsewhere<'a>(app: &'a App, path: &str, mut group: Column<'a, Msg>) -> Column<'a, Msg> {
    let Some(p) = app.states.get(path) else {
        return group;
    };
    for (_, h) in p
        .history
        .iter()
        .filter(|(_, h)| h.live_in.as_deref().is_some_and(|x| x != "protoagent"))
    {
        let host = h.live_in.clone().unwrap_or_default();
        group = group.push(
            w::btn(
                row![
                    w::dot("running"),
                    fit_text(h.title.clone(), 13.0, theme::FG_DIM),
                    w::t(format!("in {}", short(&host, 9)), 11.0, theme::FG_FAINT)
                        .font(theme::MONO),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                B::Item { active: false },
            )
            .padding(Padding::from([6, 8]).left(22))
            .width(Length::Fill)
            .on_press(Msg::OpenProject(p.path.clone())),
        );
    }
    group
}
