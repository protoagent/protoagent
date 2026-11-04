use super::*;
use crate::data::SessionState;
use crate::keys_table::Action;
use crate::DragMsg;
use components::{area, btn, fit, kbd, label, semi, session_row, state_mark, t, Kind, RowCtx, Var};
use iced::widget::{column, mouse_area, Stack};
use iced::{Background, Color};
use protoagent_ui_lib::model::{needs_me as attention, state_since};
use theme::{FG, FG_2, FG_3, HOVER, H_ROW_C, R_M, SANS_SEMI, SP1, SP2, SP3, SP4, T_BODY, T_META};

// ═══ rail: one tree, project → its sessions (docs/ui/mockup/b4.html) ═══

/// SYSTEM.md §5 attention set of the sessions in `cards`, most urgent first.
pub(super) fn needs_me<'a>(app: &'a App, cards: &[&'a HomeCard]) -> Vec<(&'a str, SessionState)> {
    let all: Vec<(&str, SessionState, &str)> = cards
        .iter()
        .flat_map(|c| &c.assignments)
        .map(|a| {
            (
                a.id.as_str(),
                app.live.dot_status(a),
                state_since(app.live.info_of(&a.id)),
            )
        })
        .collect();
    attention(&all, &app.seen_ready)
        .into_iter()
        .filter_map(|id| all.iter().find(|x| x.0 == id).map(|x| (x.0, x.1)))
        .collect()
}

/// Sessions per state of a `needs_me` list, in attention order, empty states left out.
pub(super) fn tally(nm: &[(&str, SessionState)]) -> Vec<(SessionState, usize)> {
    let mut v: Vec<(SessionState, usize)> = Vec::new();
    for (_, s) in nm {
        match v.iter_mut().find(|(k, _)| k == s) {
            Some((_, n)) => *n += 1,
            None => v.push((*s, 1)),
        }
    }
    v.sort_by_key(|(k, _)| *k);
    v
}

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

    let mut tree = Column::new().spacing(SP2);
    // open Settings is a tab of the rail, like in Warp
    if matches!(app.screen, Screen::Settings(_)) {
        let head = row![
            t("⚙", T_BODY, FG_2),
            semi("Settings", T_BODY, FG),
            space::horizontal(),
            btn("×", Kind::Quiet, true, None, Msg::CloseSettings),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .padding(Padding::from([SP1, SP3]));
        tree = tree.push(area(head, true, Msg::Noop).width(Length::Fill));
    }
    // numbers run through collapsed projects too: same as `data::flat_sessions`
    let mut n = 0usize;
    for c in &cards {
        let open = !app.collapsed.contains(&c.path);
        let sessions = data::ordered(&c.assignments, app.order.get(&c.path));
        let mut group = Column::new().push(project_header(
            app,
            c,
            open,
            current.as_deref() == Some(&c.path),
        ));
        for a in sessions {
            if open {
                let on = active_id == Some(a.id.as_str())
                    || app.drag.sess.as_deref() == Some(a.id.as_str());
                group = group.push(rail_row(app, c, a, n, on));
            }
            n += 1;
        }
        if open && c.assignments.is_empty() {
            group = group.push(
                container(t("no sessions · + to start one", T_META, FG_3))
                    .padding(Padding::from([SP1, SP3]).left(SP4 + SP4)),
            );
        }
        tree = tree.push(group);
    }

    let head = row![
        label("Workspace"),
        space::horizontal(),
        btn("+", Kind::Quiet, true, None, Msg::PickFolder),
    ]
    .align_y(Alignment::Center)
    .padding(Padding {
        top: SP3,
        right: SP3,
        bottom: SP1,
        left: SP4,
    });
    let foot = row![
        t(format!("{} running", app.home.running()), T_META, FG_3),
        space::horizontal(),
        kbd(&app
            .keys
            .pair_label(Action::SessionPrev, Action::SessionNext)),
        kbd(&app.keys.label(Action::SessionByNumber)),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center)
    .padding([SP2, SP4]);

    container(column![
        head,
        container(components::scroll(
            container(tree).padding(Padding::from([0.0, SP2]).bottom(SP2))
        ))
        .height(Length::Fill),
        components::hline(),
        foot,
    ])
    .width(app.rail_w)
    .height(Length::Fill)
    .into()
}

/// A bare glyph button for header controls; `shown` false keeps its width but hides it.
fn glyph<'a>(s: &str, shown: bool, m: Msg) -> El<'a> {
    if !shown {
        return container(t(s.to_string(), T_META, Color::TRANSPARENT))
            .padding([0.0, SP1])
            .into();
    }
    area(t(s.to_string(), T_META, FG_3), false, m)
        .padding([0.0, SP1])
        .into()
}

/// Project header: chevron, ★ name, needs-me badge (or the count when folded),
/// ☆ and + on hover; press-drag reorders, a click opens the project.
fn project_header<'a>(app: &'a App, c: &'a HomeCard, open: bool, current: bool) -> El<'a> {
    let hover = app.drag.proj_hover.as_deref() == Some(&c.path);
    let pinned = app.pinned.contains(&c.path);
    let nm = needs_me(app, &[c]);
    let badge: El = match nm.first() {
        Some((_, top)) => row![state_mark(*top), semi(nm.len().to_string(), T_META, FG)]
            .spacing(theme::SP_S)
            .align_y(Alignment::Center)
            .into(),
        None if !open && c.total > 0 => t(c.total.to_string(), T_META, FG_3).into(),
        None => space::horizontal().width(0).into(),
    };
    let name = if pinned {
        format!("★ {}", c.name)
    } else {
        c.name.clone()
    };
    let r = row![
        glyph(
            if open { "▾" } else { "▸" },
            true,
            Msg::ToggleProject(c.path.clone())
        ),
        fit(name, T_BODY, if current { FG } else { FG_2 }, SANS_SEMI),
        badge,
        glyph(
            if pinned { "★" } else { "☆" },
            hover,
            Msg::PinProject(c.path.clone())
        ),
        glyph(
            "+",
            hover,
            Msg::NewAdhoc {
                path: c.path.clone(),
                agent: app.new_agent.clone(),
            }
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    let head = mouse_area(
        container(r)
            .height(H_ROW_C)
            .width(Length::Fill)
            .padding(Padding::from([0.0, SP1]))
            .align_y(Alignment::Center)
            .style(move |_| container::Style {
                background: hover.then_some(Background::Color(HOVER)),
                border: iced::border::rounded(R_M),
                ..Default::default()
            }),
    )
    .interaction(if app.drag.proj.is_some() {
        iced::mouse::Interaction::Grabbing
    } else {
        iced::mouse::Interaction::Pointer
    })
    .on_press(Msg::Drag(DragMsg::ProjPress(c.path.clone())))
    .on_release(Msg::Drag(DragMsg::ProjRelease(c.path.clone())))
    .on_enter(Msg::Drag(DragMsg::ProjEnter(c.path.clone())))
    .on_exit(Msg::Drag(DragMsg::ProjExit(c.path.clone())));
    // insertion line: the dragged project lands before this one
    let drop = app.drag.proj_drop.as_deref() == Some(&c.path);
    column![
        container(space::horizontal())
            .height(theme::SP_XS)
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: drop.then_some(Background::Color(FG)),
                ..Default::default()
            }),
        head,
    ]
    .into()
}

/// Compact session row; a press-drag reorders, a click opens its terminal.
fn rail_row<'a>(app: &'a App, c: &'a HomeCard, a: &'a Assignment, n: usize, on: bool) -> El<'a> {
    let v = adapt::session_view(
        a,
        app.live.info_of(&a.id),
        app.live.dot_status(a),
        app.states.get(&c.path),
        None,
    );
    let row = session_row(
        &v,
        Var::Compact,
        RowCtx {
            on,
            num: (n < 10).then_some(n),
            show_num: app.digit_mods_held,
            right: None,
            project: &c.name,
            // the row's own button never sees the press: the drag layer above takes it
            press: Msg::Noop,
            action: Msg::Noop,
            terminal: Msg::Noop,
        },
    );
    // no `interaction` unless dragging, so the row below keeps its hover tint and pointer
    let mut drag = mouse_area(space().width(Length::Fill).height(Length::Fill))
        .on_press(Msg::Drag(DragMsg::SessPress(a.id.clone())))
        .on_enter(Msg::Drag(DragMsg::SessEnter {
            path: c.path.clone(),
            id: a.id.clone(),
        }))
        .on_exit(Msg::Drag(DragMsg::SessExit(a.id.clone())))
        .on_release(Msg::Drag(DragMsg::SessRelease {
            path: c.path.clone(),
            id: a.id.clone(),
        }));
    if app.drag.sess.is_some() {
        drag = drag.interaction(iced::mouse::Interaction::Grabbing);
    }
    Stack::with_children([row, drag.into()]).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState::*;

    #[test]
    fn tally_counts_in_attention_order() {
        let nm = [("a", Ready), ("b", Waiting), ("c", Error), ("d", Waiting)];
        assert_eq!(tally(&nm), [(Waiting, 2), (Error, 1), (Ready, 1)]);
        assert!(tally(&[]).is_empty());
    }
}
