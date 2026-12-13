//! The new-session dialog (Ctrl+N) and its setup step.

use super::*;
use iced::widget::column;

/// Projects shown at once in the Ctrl+N list.
pub(super) const NEW_ROWS: usize = 3;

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
    let mut list: Vec<El> = Vec::new();
    // a window of NEW_ROWS around the selection keeps the dialog short; search finds the rest
    let first = sel
        .saturating_sub(1)
        .min(rows.len().saturating_sub(NEW_ROWS));
    for (i, w) in rows.iter().enumerate().skip(first).take(NEW_ROWS) {
        let lk = look(app, &w.project.node);
        let right = if !w.live {
            node_word(lk.why.clone(), lk.tone).into()
        } else {
            match app
                .fl
                .fleet
                .get(&w.project.node)
                .and_then(|v| v.machine.as_ref())
            {
                Some(m) => t(
                    format!(
                        "{:.0}% CPU · {:.0}% RAM",
                        m.cpu_pct,
                        pct(m.mem_used, m.mem_total)
                    ),
                    T_META,
                    FG_3,
                )
                .into(),
                None => space::horizontal().width(0).into(),
            }
        };
        let icon: El = if w.live {
            space::horizontal().width(0).into()
        } else {
            node_mark(lk.tone)
        };
        let fg = if w.live { FG } else { FG_3 };
        let title = row![
            semi(w.name.clone(), T_BODY, fg),
            t("on", T_BODY, FG_3),
            t(w.host.clone(), T_BODY, if w.live { FG_2 } else { FG_3 }).font(MONO),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center);
        list.push(pick_row(
            icon,
            title.into(),
            id_text(tilde_remote(&w.project.path, &w.project.node)).into(),
            right,
            i == sel,
            w.live.then(|| f(FleetMsg::NewPick(i))),
        ));
    }
    if list.is_empty() {
        list.push(
            container(t(format!("No project matches “{filter}”"), T_BODY, FG_2))
                .padding(SP3)
                .into(),
        );
    }
    let mut lsum = Row::new().spacing(SP1);
    for (l, risk) in launch_tags(&app.launch.opts, &app.launch.agent) {
        lsum = lsum.push(pill(l, risk));
    }
    let agent = row![
        components::ag(&app.launch.agent),
        t(app.launch.agent.clone(), T_BODY, FG),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center);
    let settings = iced::widget::button(
        row![agent, lsum, t("Settings ›", T_META, FG_3)]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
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
    .on_press_maybe(
        rows.get(sel)
            .filter(|w| w.live)
            .map(|_| f(FleetMsg::NewSetup(true))),
    );
    let body = column![
        input("Filter projects and nodes", filter, false)
            .id(NEW_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::NewFilter(s)))
            .on_submit(f(FleetMsg::Enter)),
        // shortcut: no scroll, the list grows with the projects; a scrollable here fills the window
        components::boxed_list(list),
        settings,
    ]
    .spacing(SP3);
    let pick = rows.get(sel).filter(|w| w.live);
    let foot = row![
        hints(&[("↑↓", "where"), ("Tab", "settings")]),
        space::horizontal(),
        start_btn(pick.map(|w| w.host.as_str()))
    ]
    .align_y(Alignment::Center);
    frame("New session".into(), true, body.into(), foot.into(), 560.0)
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
