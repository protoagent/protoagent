//! The new-session dialog (Ctrl+N) and its setup step.

use super::*;
use crate::persist;
use iced::widget::column;

/// Projects shown at once in the Ctrl+N list.
pub(super) const NEW_ROWS: usize = 6;

/// Width of the new-session dialog on step 1.
const NEW_DIALOG_W: f32 = 820.0;

/// Height of the unified split body so all 6 project rows fit cleanly without clipping.
const PANEL_MIN_H: f32 = 388.0;

/// Width of the selection pill on a selected project row (SYSTEM.md §3).
const SEL_PILL_W: f32 = 3.0;

/// Inset from top and bottom of the selected project row pill.
const SEL_PILL_INSET: f32 = 6.0;

/// A project row inside the New session dialog: neutral `OVERLAY` selection card with an inset
/// `3px` `FG` left pill (SYSTEM.md §3) and measured ellipsis truncation on title and path.
fn project_row<'a>(
    icon: El<'a>,
    name: String,
    path: String,
    right: Option<El<'a>>,
    on: bool,
    live: bool,
    msg: Option<Msg>,
) -> El<'a> {
    let fg = if live { FG } else { FG_3 };
    let text_col = column![
        components::fit(name, T_BODY, fg, theme::SANS_SEMI),
        components::fit(path, T_META, FG_3, MONO),
    ]
    .spacing(2)
    .width(Length::Fill);

    let mut content = row![container(icon).center_x(20), text_col]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .width(Length::Fill);
    if let Some(r) = right {
        content = content.push(r);
    }

    let inner = container(content)
        .padding(Padding {
            top: SP_S,
            right: SP2,
            bottom: SP_S,
            left: SP2 + SEL_PILL_W + SP1,
        })
        .width(Length::Fill);

    let body: El<'a> = if on {
        let pill = container(
            container(space::vertical())
                .width(SEL_PILL_W)
                .height(Length::Fill)
                .style(|_| components::surface(FG, FG, theme::R_PILL)),
        )
        .padding(Padding {
            top: SEL_PILL_INSET,
            right: 0.0,
            bottom: SEL_PILL_INSET,
            left: SP1,
        })
        .height(Length::Fill);
        iced::widget::Stack::with_children([inner.into(), pill.into()]).into()
    } else {
        inner.into()
    };

    let btn_style = move |_: &iced::Theme, s: iced::widget::button::Status| {
        let hot = matches!(s, iced::widget::button::Status::Hovered);
        let bg = if on {
            OVERLAY
        } else if hot {
            theme::HOVER
        } else {
            iced::Color::TRANSPARENT
        };
        let border_col = if on { LINE_2 } else { iced::Color::TRANSPARENT };
        iced::widget::button::Style {
            background: Some(iced::Background::Color(bg)),
            border: components::edge(border_col, R_M),
            ..Default::default()
        }
    };
    match msg {
        Some(m) => iced::widget::button(body)
            .padding(0)
            .width(Length::Fill)
            .style(btn_style)
            .on_press(m)
            .into(),
        None => container(body).width(Length::Fill).into(),
    }
}

fn node_telemetry(app: &App, node: &NodeId) -> Option<String> {
    let m = if node.is_local() {
        app.fl.fleet.local_machine.as_ref()
    } else {
        app.fl.fleet.get(node).and_then(|v| v.machine.as_ref())
    }?;
    Some(format!(
        "{:.0}% CPU · {:.0}% RAM",
        m.cpu_pct,
        pct(m.mem_used, m.mem_total)
    ))
}

fn more_btn<'a>(label: &'a str, enabled: bool) -> El<'a> {
    iced::widget::button(t(label.to_string(), T_META, FG_3))
        .padding([SP1, SP2])
        .style(|_, s| iced::widget::button::Style {
            background: matches!(s, iced::widget::button::Status::Hovered)
                .then_some(iced::Background::Color(theme::HOVER)),
            border: iced::Border {
                radius: theme::R_S.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .on_press_maybe(enabled.then_some(Msg::Fleet(FleetMsg::NewSetup(true))))
        .into()
}

fn context_bar<'a>(app: &'a App) -> El<'a> {
    let set = |prompt: String| {
        let mut o = app.launch.opts.clone();
        o.prompt = prompt;
        Msg::View(ViewMsg::SetLaunch(o))
    };
    let append_token = |token: &str| {
        let mut o = app.launch.opts.clone();
        if !o.prompt.is_empty() && !o.prompt.ends_with(' ') && !o.prompt.ends_with('\n') {
            o.prompt.push(' ');
        }
        o.prompt.push_str(token);
        Msg::View(ViewMsg::SetLaunch(o))
    };
    let inp = input("Initial prompt or @file…", &app.launch.opts.prompt, false)
        .on_input(set)
        .width(Length::Fill);
    let attach = row![
        components::toggle_chip(
            "Clipboard",
            false,
            false,
            Msg::Fleet(FleetMsg::NewAttachClipboard),
        ),
        components::toggle_chip("@file", false, false, append_token("@")),
        components::toggle_chip("Diff", false, false, append_token("@git-diff ")),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center);
    column![inp, attach].spacing(SP_S).into()
}

/// Splits nodes into live (selectable) and unreachable while keeping each group's order.
fn partition_nodes<T>(items: Vec<T>, is_live: impl Fn(&T) -> bool) -> (Vec<T>, Vec<T>) {
    items.into_iter().partition(is_live)
}

/// Top node selector: live clickable chips first, then a subtle divider and borderless
/// dimmed offline labels (hover tooltip carries the state word).
fn node_pills<'a>(app: &'a App, active: &NodeId) -> El<'a> {
    let nodes: Vec<_> = app
        .node_ids()
        .into_iter()
        .map(|id| {
            let lk = look(app, &id);
            (id, lk)
        })
        .collect();
    let (live, dead) = partition_nodes(nodes, |(_, lk)| lk.live);
    let has_both = !live.is_empty() && !dead.is_empty();
    let mut r = Row::new().spacing(SP1).align_y(Alignment::Center);
    for (id, lk) in live {
        let host = app.node_host(&id);
        let on = &id == active;
        r = r.push(components::node_chip(
            lk.tone,
            host,
            on,
            Msg::Fleet(FleetMsg::NewPickNode(id)),
        ));
    }
    if has_both {
        r = r.push(
            container(
                container(space::vertical())
                    .width(1)
                    .height(14)
                    .style(|_| components::surface(LINE_2, LINE_2, 0.0)),
            )
            .padding([0.0, SP1]),
        );
    }
    for (id, lk) in dead {
        let host = app.node_host(&id);
        let tip = format!("{host} · {}", lk.word);
        r = r.push(components::node_chip_offline(lk.tone, host, tip));
    }
    r.wrap().vertical_spacing(SP1).into()
}

/// Agent list partitioned into available (interactive, first) and unavailable (greyed out, last)
/// for the selected node.
fn agent_list<'a>(app: &'a App, node: &NodeId) -> El<'a> {
    let (avail, unavail) = app.new_session_node_agents(node);
    let mut r = Row::new().spacing(SP1).align_y(Alignment::Center);
    for a in avail {
        let on = a == app.launch.agent;
        r = r.push(components::agent_chip(
            &a,
            on,
            Some(Msg::View(ViewMsg::SetAgent(a.clone()))),
        ));
    }
    for a in unavail {
        r = r.push(components::agent_chip(&a, false, None));
    }
    r.wrap().vertical_spacing(SP1).into()
}

pub(super) fn new_session<'a>(
    app: &'a App,
    filter: &'a str,
    sel: usize,
    setup: Option<usize>,
) -> El<'a> {
    if let Some(at) = setup {
        return new_session_setup(app, at);
    }
    let f = Msg::Fleet;
    let rows = app.new_session_rows(filter);
    let pick = rows.get(sel).filter(|w| w.live);
    let node = pick
        .map(|w| w.project.node.clone())
        .unwrap_or_else(NodeId::local);
    let fields = crate::modal::launch_fields(
        &app.launch.agent,
        &app.launch.opts,
        app.launch.node_catalogs(&node),
    );
    let set = |o| Msg::View(ViewMsg::SetLaunch(o));

    let omni = input(
        "Filter node, project, agent, or model (e.g. gpu agy opus proto)…",
        filter,
        false,
    )
    .id(NEW_INPUT)
    .on_input(|s| Msg::Fleet(FleetMsg::NewFilter(s)))
    .on_submit(f(FleetMsg::Enter));

    let mut where_bar = row![semi("Where", T_META, FG_3), node_pills(app, &node)]
        .spacing(SP2)
        .align_y(Alignment::Center);
    if let Some(stats) = node_telemetry(app, &node) {
        where_bar = where_bar
            .push(space::horizontal())
            .push(t(stats, T_META, FG_3));
    }

    // Projects on the active node, keeping global indices into `rows` for `NewPick`.
    let node_rows: Vec<(usize, &_)> = rows
        .iter()
        .enumerate()
        .filter(|(_, w)| w.project.node == node)
        .collect();
    let local_sel = node_rows.iter().position(|(gi, _)| *gi == sel).unwrap_or(0);
    let first = local_sel
        .saturating_sub(1)
        .min(node_rows.len().saturating_sub(NEW_ROWS));
    let mut list: Vec<El> = Vec::new();
    for (local_i, (global_i, w)) in node_rows.iter().enumerate().skip(first).take(NEW_ROWS) {
        let lk = look(app, &w.project.node);
        let right = (!w.live).then(|| node_word(lk.why.clone(), lk.tone).into());
        let icon: El = if local_i < 9 {
            kbd(&format!("{}", local_i + 1))
        } else {
            space::horizontal().width(0).into()
        };
        list.push(project_row(
            icon,
            w.name.clone(),
            tilde_remote(&w.project.path, &w.project.node),
            right,
            *global_i == sel,
            w.live,
            w.live.then(|| f(FleetMsg::NewPick(*global_i))),
        ));
    }
    if list.is_empty() {
        list.push(
            container(t(format!("No project matches “{filter}”"), T_BODY, FG_2))
                .padding(SP3)
                .into(),
        );
    }
    let proj_head = row![
        semi("Projects", T_META, FG_3),
        space::horizontal(),
        t(format!("{}", node_rows.len()), T_META, FG_3),
    ]
    .align_y(Alignment::Center);
    let left_card = column![proj_head, column(list).spacing(SP1)].spacing(SP2);
    let left = container(left_card)
        .padding(SP3)
        .width(Length::FillPortion(5))
        .height(Length::Fill);

    let mut card =
        column![column![semi("Agent", T_META, FG_3), agent_list(app, &node)].spacing(SP1)]
            .spacing(SP3);

    if let Some(mf) = fields.iter().find(|fl| fl.title == "Model") {
        let seg = components::seg(
            mf.opts
                .iter()
                .enumerate()
                .map(|(j, (l, o))| (l.clone(), j == mf.cur, set(o.clone())))
                .collect(),
        );
        card = card.push(column![semi("Model", T_META, FG_3), seg].spacing(SP1));
    }

    if let Some(ef) = fields.iter().find(|fl| fl.title == "Effort") {
        let seg = components::seg(
            ef.opts
                .iter()
                .enumerate()
                .map(|(j, (l, o))| (l.clone(), j == ef.cur, set(o.clone())))
                .collect(),
        );
        card = card.push(column![semi("Effort", T_META, FG_3), seg].spacing(SP1));
    }

    let mut toggles = Row::new().spacing(SP1).align_y(Alignment::Center);
    if let Some(pf) = fields.iter().find(|fl| fl.title == "Permissions") {
        if let Some((plabel, _)) = pf.opts.get(pf.cur) {
            let next = pf.opts[(pf.cur + 1) % pf.opts.len()].1.clone();
            let risk = plabel.contains("Bypass") || plabel.contains('⚠');
            toggles = toggles.push(components::toggle_chip(plabel, risk, risk, set(next)));
        }
    }
    let mut wt_opts = app.launch.opts.clone();
    wt_opts.worktree = !wt_opts.worktree;
    toggles = toggles.push(components::toggle_chip(
        "Worktree",
        app.launch.opts.worktree,
        false,
        set(wt_opts),
    ));
    if persist::agent_caps(&app.launch.agent).headless {
        let mut h_opts = app.launch.opts.clone();
        h_opts.headless = !h_opts.headless;
        toggles = toggles.push(components::toggle_chip(
            if app.launch.opts.headless {
                "Feed"
            } else {
                "Terminal"
            },
            app.launch.opts.headless,
            false,
            set(h_opts),
        ));
    }
    card = card.push(column![semi("Options", T_META, FG_3), toggles.wrap()].spacing(SP1));
    card = card.push(column![semi("Context", T_META, FG_3), context_bar(app)].spacing(SP1));
    card = card.push(space::vertical());
    card = card.push(
        row![
            space::horizontal(),
            more_btn("More settings ›", pick.is_some()),
        ]
        .align_y(Alignment::Center),
    );

    let right = container(card)
        .padding(SP3)
        .width(Length::FillPortion(6))
        .height(Length::Fill);

    let vline = container(space::vertical())
        .width(1)
        .height(Length::Fill)
        .style(|_| components::surface(LINE, LINE, 0.0));
    let split = boxed(
        row![left, vline, right].height(PANEL_MIN_H),
        RAISED,
        LINE,
        R_L,
    )
    .width(Length::Fill);

    let body = column![omni, where_bar, split].spacing(SP3);
    let foot = row![
        hints(&[
            ("↑↓", "project"),
            ("Alt+←→", "node"),
            ("Alt+M", "model"),
            ("Alt+W", "worktree"),
        ]),
        space::horizontal(),
        start_btn(pick.map(|w| w.host.as_str()))
    ]
    .align_y(Alignment::Center);
    frame(
        "New session".into(),
        true,
        body.into(),
        foot.into(),
        NEW_DIALOG_W,
    )
}

/// The new-session dialog's Start button; `host` is the picked live row's.
pub(super) fn start_btn<'a>(host: Option<&str>) -> El<'a> {
    let f = Msg::Fleet;
    btn(
        &host.map_or_else(|| "Start".to_string(), |h| format!("Start on {h}")),
        Kind::Primary,
        false,
        Some("Enter"),
        f(FleetMsg::NewStart),
    )
    .on_press_maybe(host.map(|_| f(FleetMsg::NewStart)))
    .into()
}

/// Width of the setup step's row titles.
pub(super) const SETUP_LABEL_W: f32 = 96.0;

/// The second step of the new-session dialog: the agent as cards, then its settings as
/// segmented controls; `at` is the row the arrows change.
pub(super) fn new_session_setup(app: &App, at: usize) -> El<'_> {
    let f = Msg::Fleet;
    let pick = app.new_session_pick();
    let back = iced::widget::button(
        row![
            t("‹", T_TITLE, FG_3),
            column![
                row![
                    semi(
                        pick.as_ref().map_or(String::new(), |w| w.name.clone()),
                        T_BODY,
                        FG
                    ),
                    t("on", T_BODY, FG_3),
                    t(
                        pick.as_ref().map_or(String::new(), |w| w.host.clone()),
                        T_BODY,
                        FG_2
                    )
                    .font(MONO),
                ]
                .spacing(SP_S),
                id_text(pick.as_ref().map_or(String::new(), |w| {
                    tilde_remote(&w.project.path, &w.project.node)
                })),
            ]
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    )
    .padding(0)
    .style(|_, _| iced::widget::button::Style::default())
    .on_press(f(FleetMsg::NewSetup(false)));
    let rows = app.setup_rows();
    let at = at.min(rows.len() - 1);
    let mut card = column![].spacing(SP3);
    for (i, r) in rows.into_iter().enumerate() {
        if i == 0 {
            let mut cards = Row::new().spacing(SP2);
            for (j, (name, msg)) in r.opts.into_iter().enumerate() {
                cards = cards.push(components::agent_card(&name, j == r.cur, msg));
            }
            let title = semi(r.title, T_META, if i == at { FG } else { FG_3 });
            card = card.push(column![title, cards].spacing(SP2));
            continue;
        }
        let title = semi(r.title, T_META, if i == at { FG } else { FG_3 });
        let seg = components::seg(
            r.opts
                .into_iter()
                .enumerate()
                .map(|(j, (l, m))| (l, j == r.cur, m))
                .collect(),
        );
        card = card.push(
            row![container(title).width(SETUP_LABEL_W), seg]
                .spacing(SP2)
                .align_y(Alignment::Center),
        );
    }
    let body = column![
        back,
        components::boxed_list(vec![container(card).padding(SP3).into()]),
    ]
    .spacing(SP3);
    let foot = row![
        hints(&[("↑↓", "setting"), ("←→", "change"), ("Esc", "back")]),
        space::horizontal(),
        start_btn(pick.as_ref().map(|w| w.host.as_str()))
    ]
    .align_y(Alignment::Center);
    frame("New session".into(), true, body.into(), foot.into(), 560.0)
}

#[cfg(test)]
mod tests {
    use super::partition_nodes;

    #[test]
    fn partition_nodes_keeps_order_within_live_and_dead_groups() {
        let items = vec![
            ("local", true),
            ("gpu-box", false),
            ("place", true),
            ("alf", false),
        ];
        let (live, dead) = partition_nodes(items, |(_, is_live)| *is_live);
        assert_eq!(live, vec![("local", true), ("place", true)]);
        assert_eq!(dead, vec![("gpu-box", false), ("alf", false)]);
    }

    #[test]
    fn partition_nodes_handles_all_live_and_all_offline() {
        let (live, dead) = partition_nodes(vec![("a", true), ("b", true)], |(_, ok)| *ok);
        assert_eq!(live.len(), 2);
        assert!(dead.is_empty());

        let (live, dead) = partition_nodes(vec![("a", false), ("b", false)], |(_, ok)| *ok);
        assert!(live.is_empty());
        assert_eq!(dead.len(), 2);
    }
}
