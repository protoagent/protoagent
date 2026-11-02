use super::*;
use crate::keys_table::Action;
use components::{
    area, btn, cpu_label, edge, fit, hline, session_row, state_mark, surface, t, Kind, RowCtx,
    SessionView, Var,
};
use iced::widget::column;
use theme::{
    CANVAS, FG, FG_2, FG_3, H_CTL, LINE, R_L, SANS, SP1, SP2, SP3, TERM_BG, T_BODY, T_META,
};

/// Tab strip height and pane header height (b4.html `.ttabs`, `.phd .sr.h`).
const TABS_H: f32 = 40.0;
const HEAD_H: f32 = 44.0;
const TAB_W: f32 = 240.0;

// ═══ terminal ═══

pub(super) fn terminals(app: &App) -> El<'_> {
    let ws = &app.ws;
    let Some(tab) = ws.tab() else {
        return loading();
    };

    // ——— панели ———
    let grid = iced::widget::pane_grid(&tab.grid, |pane, id, _maximized| {
        let focused = pane == tab.focus;
        let body = match ws.terms.get(id) {
            Some(t) => pane_body(app, t),
            None => loading(),
        };
        // a lone pane has no outline (b4); in a split the focused one is marked
        let solo = tab.grid.len() == 1;
        let line = if focused && !solo { FG_3 } else { LINE };
        let outline = if solo { TERM_BG } else { line };
        iced::widget::pane_grid::Content::new(body)
            .title_bar(
                iced::widget::pane_grid::TitleBar::new(pane_head(app, id))
                    .padding([0.0, SP3])
                    // the bar's bottom edge is the line under the header
                    .style(move |_| container::Style {
                        border: iced::Border {
                            radius: iced::border::Radius::default().top(R_L),
                            ..edge(line, 0.0)
                        },
                        ..surface(CANVAS, line, 0.0)
                    }),
            )
            .style(move |_| surface(TERM_BG, outline, R_L))
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .spacing(SP2)
    .on_click(Msg::PaneClicked)
    .on_drag(Msg::PaneDragged)
    .on_resize(10, Msg::PaneResized);

    let mut col = column![];
    col = col
        .push(tabs(app))
        .push(hline())
        .push(container(grid).padding(SP2).height(Length::Fill));
    container(col)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| surface(CANVAS, CANVAS, 0.0))
        .into()
}

/// The row model of session `id`, None when no project knows it (yet).
fn view_of(app: &App, id: &str) -> Option<SessionView> {
    let (p, a) = app.find(id)?;
    Some(adapt::session_view(
        a,
        p.info_of(&a.id),
        p.dot_status(a),
        Some(p),
        None,
    ))
}

/// Tabs (named after their focused pane) and the inspector toggle.
fn tabs(app: &App) -> El<'_> {
    let mut r = Row::new().spacing(SP1).align_y(Alignment::Center);
    for (i, tab) in app.ws.tabs.iter().enumerate() {
        let on = i == app.ws.active;
        let id = tab.grid.get(tab.focus).map_or("", String::as_str);
        let color = if on { FG } else { FG_2 };
        let label: El = match view_of(app, id) {
            Some(v) => row![state_mark(v.state), fit(v.name, T_BODY, color, SANS)]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .into(),
            None => fit(id.to_string(), T_BODY, color, SANS),
        };
        r = r.push(
            area(
                container(label)
                    .padding([0.0, SP3])
                    .height(H_CTL)
                    .align_y(Alignment::Center),
                on,
                Msg::SelectTab(i),
            )
            .width(TAB_W),
        );
    }
    let insp = if app.inspector_open {
        "Hide inspector"
    } else {
        "Inspector"
    };
    r = r.push(space::horizontal()).push(btn(
        insp,
        Kind::Quiet,
        true,
        Some(&app.keys.label(Action::ToggleInspector)),
        Msg::ToggleInspector,
    ));
    container(r)
        .padding([0.0, SP2])
        .height(TABS_H)
        .align_y(Alignment::Center)
        .clip(true)
        .into()
}

/// The header note of an exited session; a failed one is read-only (`key_resumes`).
fn exit_note(status: &str, code: i32) -> String {
    if crate::termworker::key_resumes(status) {
        format!("{status} ({code}) — press any key to resume")
    } else {
        format!("{status} ({code}) — read-only")
    }
}

/// Pane header: the session's Header row; right: resources, or the connection when not live.
/// Restart, split, close, pin and copy id live in the palette; split and close also on keys.
fn pane_head<'a>(app: &'a App, id: &'a str) -> El<'a> {
    let conn = match app.ws.terms.get(id).map(|t| &t.conn) {
        Some(Conn::Connected) => None,
        Some(Conn::Exited { status, code }) => Some(exit_note(status, *code)),
        Some(Conn::Lost) => Some("reconnecting…".into()),
        _ => Some("connecting…".into()),
    };
    let head: El = match view_of(app, id) {
        Some(v) => {
            let right = conn.or_else(|| {
                (!v.ram.is_empty()).then(|| format!("CPU {} · RAM {}", cpu_label(v.cpu), v.ram))
            });
            let right = right.map(|s| -> El {
                let note = t(s, T_META, FG_3);
                match app.ws.terms.get(id) {
                    Some(TermScreen {
                        conn: Conn::Exited { status, .. },
                        path,
                        ..
                    }) if !crate::termworker::key_resumes(status) => {
                        let restart = Msg::RestartAssignment {
                            path: path.clone(),
                            id: id.to_string(),
                        };
                        row![note, btn("Restart", Kind::Primary, true, None, restart)]
                            .spacing(SP2)
                            .align_y(Alignment::Center)
                            .into()
                    }
                    _ => note.into(),
                }
            });
            let cx = RowCtx {
                on: false,
                num: None,
                show_num: false,
                right,
                project: "",
                press: Msg::Noop,
                action: Msg::Noop,
                terminal: Msg::Noop,
            };
            session_row(&v, Var::Header, cx)
        }
        None => row![
            fit(id.to_string(), T_BODY, FG, SANS),
            t(conn.unwrap_or_default(), T_META, FG_3)
        ]
        .spacing(SP3)
        .align_y(Alignment::Center)
        .into(),
    };
    container(head)
        .width(Length::Fill)
        .height(HEAD_H)
        .align_y(Alignment::Center)
        .clip(true)
        .into()
}

/// Терминал панели: ввод идёт прямо в TUI агента.
fn pane_body<'a>(app: &'a App, t: &'a TermScreen) -> El<'a> {
    // сетка подгоняется под реальную область виджета; размер уходит в PTY через воркер
    let shared = Arc::clone(&t.shared);
    let id = t.id.clone();
    let ctrl_scroll = app.ctrl_scroll;
    let mouse_mods = app.keys.mouse_mods();
    let body = responsive(move |size| {
        let resized = {
            let mut s = shared.lock().unwrap();
            s.fit(size.width, size.height);
            s.pending_pty.is_some()
        };
        if resized {
            crate::term_cmd(&id, crate::TermCmd::Wake);
        }
        let id = id.clone();
        // shader draws the grid; the canvas on top handles input, the hover link and the scrollbar
        let grid = iced::widget::shader(gpu::Grid {
            shared: Arc::clone(&shared),
        })
        .width(Length::Fill)
        .height(Length::Fill);
        // canvas по умолчанию 100×100 px — растягиваем на всю область
        let canvas: El = iced::Element::new(
            iced::widget::canvas(TerminalWidget::new(
                Arc::clone(&shared),
                ctrl_scroll,
                mouse_mods,
            ))
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .map(move |m: TermWidgetMsg| Msg::Term(id.clone(), m));
        iced::widget::stack![grid, canvas].into()
    });
    // inside the pane's rounded border, as b4.html `.term` pads its text
    container(body)
        .padding(SP3)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::exit_note;

    #[test]
    fn a_failed_pane_does_not_offer_a_key() {
        assert_eq!(exit_note("failed", 1), "failed (1) — read-only");
        assert!(exit_note("stopped", 0).ends_with("press any key to resume"));
    }
}
