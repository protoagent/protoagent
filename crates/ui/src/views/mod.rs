//! Screens and the shell (docs/ui/mockup/b4.html, docs/ui/SYSTEM.md):
//! header / [rail | center | inspector].

use crate::data::{self, HomeCard, ProjectState};
use crate::{
    App, Conn, DaemonMsg, InspectorTab, LayoutMsg, ModalMsg, Msg, NavMsg, NeedKey, PaletteMsg,
    PaneMsg, PrMsg, ProjectKey, RoleMsg, Screen, SessionKey, SessionMsg, TermMsg, TermScreen,
    ViewMsg, WindowMsg,
};

use iced::widget::{column, container, pick_list, responsive, row, space, Column, Row};
use iced::{Alignment, Element, Length, Padding};
use protoagent_core::store::Assignment;
use protoagent_ui_lib::termw::{gpu, TermWidgetMsg, TerminalWidget};
use protoagent_ui_lib::{components, theme};
use std::sync::Arc;

pub(crate) mod adapt;
pub(crate) mod feed;
pub(crate) mod files;
mod fleet;
mod header;
mod history;
mod home;
mod inspector;
mod project;
mod prs;
mod queue;
mod rail;
mod run;
mod settings;
pub(crate) mod terminal;

pub use fleet::{dialog, toast};
use header::header;
use history::history;
use home::home;
pub(crate) use inspector::error::{tail_lines, tail_stale};
use inspector::inspector;
use inspector::resources::mb;
use project::project;
pub(crate) use project::session_label;
use prs::prs;
pub use queue::overlay;
pub(crate) use queue::{QueueMsg, QueueUi};
use rail::rail;
use terminal::terminals;

pub const RAIL_W: f32 = 300.0;
pub const INSPECTOR_W: f32 = 310.0;

type El<'a> = Element<'a, Msg>;

// ═══ каркас ═══

pub fn shell(app: &App) -> El<'_> {
    let center: El = match &app.screen {
        Screen::Home => home(app),
        Screen::Project(path) => match app.states.get(path) {
            Some(p) => project(app, p),
            None => loading(),
        },
        Screen::Terminal => terminals(app, crate::workspace::Win::Main),
        Screen::Prs(project, session) => prs(app, project, session),
        Screen::Settings(page) => settings::settings(app, *page),
        Screen::Node(id) => fleet::node_screen(app, id),
        Screen::Files => files::panel(app),
        Screen::Run(path, run) => match app.states.get(path) {
            Some(p) => run::run_screen(app, p, run),
            None => loading(),
        },
    };
    let mut main = Row::new().height(Length::Fill);
    if app.layout.rail_open {
        main = main.push(rail(app));
        // граница-ручка: курсор «↔», тянется мышью
        main = main.push(drag_handle(true));
    }
    // the first slot stays when empty: the banner must not shift `center` in the widget tree
    // about the local daemon: the one the UI starts
    let local = app.local();
    let notice: El = if !local.ok {
        components::banner(
            "Daemon is not running",
            "Sessions keep their state on disk and resume on start.",
            "Start daemon",
            Msg::Daemon(DaemonMsg::Start),
        )
    } else if local.home.projects_error.is_some() {
        // after an update the old daemon cannot list projects: the empty list is not "no projects"
        components::banner(
            "Daemon cannot list projects",
            "It runs an older build. Restart it; sessions resume.",
            "Restart daemon",
            Msg::Daemon(DaemonMsg::Restart),
        )
    } else if app.halted() {
        components::banner_quiet(
            "All sessions stopped",
            "No session starts or resumes until you resume work.",
            "Resume work",
            Msg::Daemon(DaemonMsg::Halt(None, false)),
        )
    } else if let Some(id) = app.halted_nodes().first() {
        // some nodes run, this one does not: say which, resume only it
        components::banner_quiet(
            &format!("Sessions blocked on {}", app.node_host(id)),
            "No session starts or resumes there until you resume work.",
            "Resume work",
            Msg::Daemon(DaemonMsg::Halt(Some(id.clone()), false)),
        )
    } else {
        column![].into()
    };
    let mut work = Row::new().height(Length::Fill);
    // the Files screen is the browser itself: no split dock beside it
    let dock = match app.screen {
        Screen::Files => crate::app::FilesDock::Closed,
        _ => app.files.dock,
    };
    match dock {
        crate::app::FilesDock::Split => {
            work = work.push(files::panel(app)).push(files_drag_handle()).push(
                container(column![notice, center])
                    .width(Length::Fill)
                    .height(Length::Fill),
            );
        }
        crate::app::FilesDock::Closed => {
            work = work.push(
                container(column![notice, center])
                    .width(Length::Fill)
                    .height(Length::Fill),
            );
        }
    }
    // Settings, Node, PRs and Run take the whole centre: no inspector (SYSTEM.md §6).
    // On Today, hide the empty inspector until a session is selected.
    // On Project, the inspector belongs only to Sessions (SYSTEM.md §6).
    let tab_wide =
        matches!(app.screen, Screen::Project(_)) && app.project_tab != crate::ProjectTab::Sessions;
    let wide = matches!(
        app.screen,
        Screen::Settings(_)
            | Screen::Node(_)
            | Screen::Prs(_, _)
            | Screen::Run(_, _)
            | Screen::Files
    ) || (matches!(app.screen, Screen::Home) && app.selected.is_none())
        || tab_wide;
    if app.layout.inspector_open && !wide {
        work = work.push(drag_handle(false));
        work = work.push(inspector(app));
    }
    // the workspace is one plate on the darker window frame
    main = main.push(
        container(
            container(work)
                .width(Length::Fill)
                .height(Length::Fill)
                .clip(true)
                .style(|_| components::surface(theme::CANVAS, theme::LINE_2, theme::R_L)),
        )
        .padding(Padding::ZERO.right(theme::SP2).bottom(theme::SP2)),
    );
    // обёртка постоянна (дерево виджетов не меняется); движение слушаем только во время перетаскивания
    let mut main =
        iced::widget::mouse_area(main).on_release(Msg::Layout(LayoutMsg::PanelDrag(None)));
    if app.layout.panel_drag.is_some() || app.layout.files_drag {
        main = main
            .interaction(iced::mouse::Interaction::ResizingHorizontally)
            .on_move(|p| Msg::Layout(LayoutMsg::Resize(p)));
    }
    let shell = container(column![header(app), main])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(theme::DEPTH.into()),
            text_color: Some(theme::FG),
            ..Default::default()
        });
    // always stacked: the tree stays the same when a drag starts (the terminals keep state)
    iced::widget::stack![
        shell,
        terminal::drag_ghost(app),
        files::file_drag_ghost(app)
    ]
    .into()
}

/// An OS window a group was moved to (`app::windows`): its groups on the window frame, and the
/// drag ghost.
pub fn window_view(app: &App, win: crate::workspace::Win) -> El<'_> {
    let body = container(terminals(app, win))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(theme::SP2)
        .style(|_| container::Style {
            background: Some(theme::DEPTH.into()),
            text_color: Some(theme::FG),
            ..Default::default()
        });
    iced::widget::stack![body, terminal::drag_ghost(app)].into()
}

/// Sort key of a PR state: inspector order, unknown last.
pub fn pr_order(s: protoagent_ui_lib::model::PrState) -> usize {
    inspector::prs::ORDER
        .iter()
        .position(|o| *o == s)
        .unwrap_or(9)
}

/// Граница боковой панели (`left` — левой): курсор «↔», тянется мышью.
fn drag_handle<'a>(left: bool) -> El<'a> {
    iced::widget::mouse_area(
        container(components::vline())
            .center_x(5)
            .height(Length::Fill),
    )
    .interaction(iced::mouse::Interaction::ResizingHorizontally)
    .on_press(Msg::Layout(LayoutMsg::PanelDrag(Some(left))))
    .into()
}

/// Resize handle between the docked file browser and the workspace center.
fn files_drag_handle<'a>() -> El<'a> {
    iced::widget::mouse_area(
        container(components::vline())
            .center_x(5)
            .height(Length::Fill),
    )
    .interaction(iced::mouse::Interaction::ResizingHorizontally)
    .on_press(Msg::Layout(LayoutMsg::FilesDrag(true)))
    .into()
}

fn loading<'a>() -> El<'a> {
    container(components::t("loading…", theme::T_BODY, theme::FG_2))
        .padding(theme::SP4)
        .into()
}

// ═══ helpers ═══

pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!(
            "{}…",
            s.chars().take(n.saturating_sub(1)).collect::<String>()
        )
    } else {
        s.to_string()
    }
}

fn tilde(path: &str) -> String {
    // called per row per frame; HOME does not change while the UI runs
    static HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    // tests: no home, so snapshots of the fixture's paths do not depend on the machine
    let h = HOME.get_or_init(|| match cfg!(test) {
        true => String::new(),
        false => std::env::var("HOME").unwrap_or_default(),
    });
    match path.strip_prefix(h.as_str()) {
        Some(rest) if !h.is_empty() => format!("~{rest}"),
        _ => path.to_string(),
    }
}
