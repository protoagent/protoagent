//! The two-step Projects dialog: pick an existing project or browse/create a folder.

use super::*;
use iced::widget::column;
use iced::Color;

/// Width of the Projects list step.
pub(super) const PROJECTS_DIALOG_W: f32 = 560.0;
/// Cap on the project list height so actions and footer stay on screen with multiple nodes.
pub(super) const PROJECTS_LIST_MAX_H: f32 = 320.0;
/// Width of the Add project Explorer step.
pub(super) const ADD_PROJECT_W: f32 = 680.0;
/// Height of the scrollable folder list in the Explorer.
pub(super) const BROWSER_LIST_H: f32 = 290.0;
/// Width of the Nodes / Places sidebar in the Explorer.
pub(super) const EXPLORER_SIDEBAR_W: f32 = 164.0;

pub(super) fn folder_btn<'a>(label_text: &str, msg: Msg) -> El<'a> {
    iced::widget::button(
        row![
            components::icon(components::ICON_FOLDER, theme::ICON_BTN_S, FG_2),
            t(label_text.to_string(), T_BODY, FG),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP3])
    .height(H_CTL)
    .style(|_, s| iced::widget::button::Style {
        background: Some(iced::Background::Color(
            if matches!(s, iced::widget::button::Status::Hovered) {
                theme::HOVER
            } else {
                theme::BTN_BG
            },
        )),
        border: components::edge(LINE_2, R_M),
        ..Default::default()
    })
    .on_press(msg)
    .into()
}

/// The two-step Projects dialog (Ctrl Shift N / Cmd Shift N): list + unified folder explorer.
pub(super) fn projects_dialog<'a>(
    app: &'a App,
    filter: &'a str,
    sel: usize,
    create: Option<&'a NewProjectForm>,
) -> El<'a> {
    if let Some(form) = create {
        return projects_create(app, form);
    }
    let f = Msg::Fleet;
    let rows = app.project_dialog_rows(filter);
    let mut list: Vec<El> = Vec::new();
    for (i, c) in rows.iter().enumerate() {
        let pinned = app.rail.pinned.contains(&c.key());
        let live = &app.node(&c.key().node).live;
        let mut marks = row![].spacing(SP2).align_y(Alignment::Center);
        let mut any = false;
        for k in [
            SessionState::Waiting,
            SessionState::Error,
            SessionState::Ready,
            SessionState::Running,
        ] {
            let n = c
                .assignments
                .iter()
                .filter(|a| live.dot_status(a) == k)
                .count();
            if n > 0 {
                any = true;
                marks = marks.push(
                    row![components::state_mark(k), t(n.to_string(), T_META, FG_2)]
                        .spacing(SP1)
                        .align_y(Alignment::Center),
                );
            }
        }
        if !any {
            let l = match c.assignments.len() {
                0 => "no sessions".to_string(),
                n => format!("{n} {}", SessionState::Done.label()),
            };
            marks = marks.push(t(l, T_META, FG_3));
        }
        let removable = !c.general
            && !c.assignments.iter().any(|a| {
                live.info_of(&a.id).is_some_and(|info| {
                    matches!(
                        info.status,
                        protoagent_protocol::Status::Running
                            | protoagent_protocol::Status::Restarting
                    )
                })
            });
        let mut right = row![marks].spacing(SP2).align_y(Alignment::Center);
        if removable {
            let forget = Msg::Nav(NavMsg::ForgetOpen(c.key(), c.name.clone()));
            right = right.push(components::icon_btn_s(
                components::ICON_TRASH,
                Kind::Quiet,
                forget,
            ));
        }
        let star: El = area(
            components::icon(
                if pinned {
                    components::ICON_STAR_ON
                } else {
                    components::ICON_STAR
                },
                13.0,
                if pinned { FG_2 } else { FG_3 },
            ),
            false,
            Msg::Session(SessionMsg::PinProject(c.key())),
        )
        .into();
        let title: El = if app.has_fleet() {
            row![
                semi(c.name.clone(), T_BODY, FG),
                t("on", T_BODY, FG_3),
                t(app.node_host(&c.node), T_BODY, FG_2).font(MONO),
            ]
            .spacing(SP_S)
            .align_y(Alignment::Center)
            .into()
        } else {
            semi(c.name.clone(), T_BODY, FG).into()
        };
        list.push(pick_row(
            star,
            title,
            id_text(tilde_remote(&c.path, &c.node)).into(),
            right.into(),
            i == sel,
            Some(f(FleetMsg::ProjectsPick(i))),
        ));
    }
    if list.is_empty() {
        list.push(
            container(t(format!("No project matches “{filter}”"), T_BODY, FG_2))
                .padding(SP3)
                .into(),
        );
    }

    let create_btn = iced::widget::button(
        row![
            components::icon(components::ICON_PLUS, theme::ICON_BTN_S, FG_2),
            t("Add project", T_BODY, FG),
            t("›", T_META, FG_3),
        ]
        .spacing(SP_S)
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
    .on_press(f(FleetMsg::ProjectsCreateStep(true)));

    let actions = row![
        folder_btn("Open folder…", f(FleetMsg::ProjectsBrowse)),
        space::horizontal(),
        create_btn,
    ]
    .align_y(Alignment::Center);

    let list_el: El = if list.len() > 6 {
        container(components::scroll(components::boxed_list(list)))
            .height(PROJECTS_LIST_MAX_H)
            .into()
    } else {
        components::boxed_list(list)
    };
    let body = column![
        input("Filter projects…", filter, false)
            .id(PROJECTS_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::ProjectsFilter(s)))
            .on_submit(f(FleetMsg::Enter)),
        list_el,
        actions,
    ]
    .spacing(SP3);

    let picked = rows.get(sel);
    let open_label = picked.map_or_else(|| "Open".to_string(), |c| format!("Open {}", c.name));
    let open_btn = btn(
        &open_label,
        Kind::Primary,
        false,
        Some("Enter"),
        f(FleetMsg::ProjectsOpenSelected),
    )
    .on_press_maybe(picked.map(|_| f(FleetMsg::ProjectsOpenSelected)));
    let foot = row![
        hints(&[("↑↓", "select"), ("Tab", "add project")]),
        space::horizontal(),
        open_btn,
    ]
    .align_y(Alignment::Center);
    frame(
        "Projects".into(),
        true,
        body.into(),
        foot.into(),
        PROJECTS_DIALOG_W,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderKind {
    Added,
    HasProjectFiles,
    Plain,
}

fn classify_folder(
    app: &App,
    node: &NodeId,
    base: &str,
    name: &str,
    project_dirs: &[String],
) -> FolderKind {
    let base = base.trim_end_matches('/');
    let full = if base.is_empty() {
        format!("/{name}")
    } else {
        format!("{base}/{name}")
    };
    if app
        .nodes
        .get(node)
        .is_some_and(|nv| nv.home.cards.iter().any(|c| c.path == full))
    {
        return FolderKind::Added;
    }
    if project_dirs.iter().any(|x| x == name) {
        return FolderKind::HasProjectFiles;
    }
    FolderKind::Plain
}

fn neutral_pill<'a>(label: impl Into<String>, fg: Color, bg: Color, border_c: Color) -> El<'a> {
    container(t(label.into(), theme::T_CAP, fg))
        .padding([2.0, SP2])
        .style(move |_| components::surface(bg, border_c, theme::R_S))
        .into()
}

fn new_folder_btn<'a>(msg: Msg) -> El<'a> {
    iced::widget::button(
        row![
            components::icon(components::ICON_PLUS, theme::ICON_BTN_S, FG_2),
            t("New folder", T_BODY, FG),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP3])
    .height(H_CTL)
    .style(|_, s| iced::widget::button::Style {
        background: Some(iced::Background::Color(
            if matches!(s, iced::widget::button::Status::Hovered) {
                theme::HOVER
            } else {
                theme::BTN_BG
            },
        )),
        border: components::edge(LINE_2, R_M),
        ..Default::default()
    })
    .on_press(msg)
    .into()
}

fn folder_row_el<'a>(name: &str, kind: FolderKind, next_path: String) -> El<'a> {
    let f = Msg::Fleet;
    let (glyph, glyph_c, name_el, right_el): (&'static str, Color, El<'a>, El<'a>) = match kind {
        FolderKind::Added => (
            components::ICON_BRAND,
            FG,
            semi(name.to_string(), T_BODY, FG).into(),
            neutral_pill("Added", FG_2, theme::PICKED, LINE_2),
        ),
        FolderKind::HasProjectFiles => (
            components::ICON_BRAND,
            FG_2,
            t(name.to_string(), T_BODY, FG).into(),
            neutral_pill("protoagent", FG_3, RAISED, LINE_2),
        ),
        FolderKind::Plain => (
            components::ICON_FOLDER,
            FG_3,
            t(name.to_string(), T_BODY, FG_2).into(),
            t("›", T_META, FG_3).into(),
        ),
    };

    let bg = if matches!(kind, FolderKind::Added) {
        RAISED
    } else {
        Color::TRANSPARENT
    };

    let content = row![
        components::icon(glyph, theme::ICON_BTN_S, glyph_c),
        name_el,
        space::horizontal(),
        right_el,
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)
    .padding([SP2, SP3])
    .width(Length::Fill);

    iced::widget::button(content)
        .padding(0)
        .width(Length::Fill)
        .style(move |_, s| iced::widget::button::Style {
            background: Some(iced::Background::Color(
                if matches!(s, iced::widget::button::Status::Hovered) {
                    theme::HOVER
                } else {
                    bg
                },
            )),
            border: components::edge(Color::TRANSPARENT, R_M),
            ..Default::default()
        })
        .on_press(f(FleetMsg::ProjectRemoteBrowse(next_path)))
        .into()
}

fn browser_rows<'a>(app: &'a App, form: &'a NewProjectForm) -> El<'a> {
    let b = &form.browser;
    if b.loading && b.dirs.is_empty() {
        return container(t("Loading folders…", T_META, FG_3))
            .height(BROWSER_LIST_H)
            .padding(SP3)
            .into();
    }
    let base = b.path.trim_end_matches('/');
    let mut rows: Vec<El<'a>> = Vec::new();
    for d in &b.dirs {
        let next = if base.is_empty() {
            format!("/{d}")
        } else {
            format!("{base}/{d}")
        };
        let kind = classify_folder(app, &form.node, &b.path, d, &b.project_dirs);
        rows.push(folder_row_el(d, kind, next));
    }
    if rows.is_empty() {
        rows.push(
            container(t("No subfolders here", T_META, FG_3))
                .padding(SP3)
                .into(),
        );
    }
    container(components::scroll(components::boxed_list(rows)))
        .height(BROWSER_LIST_H)
        .into()
}

/// Step 2 of the Projects dialog: unified local/remote folder Explorer with Nodes & Places
/// sidebar, inline `+ New folder`, and neutral project badges (`Added`, `protoagent`).
pub(super) fn projects_create<'a>(app: &'a App, form: &'a NewProjectForm) -> El<'a> {
    let f = Msg::Fleet;
    let back: El<'a> = iced::widget::button(
        row![t("‹", T_TITLE, FG_3), semi("All projects", T_BODY, FG_2)]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding(0)
    .style(|_, _| iced::widget::button::Style::default())
    .on_press(f(FleetMsg::ProjectsCreateStep(false)))
    .into();

    let node_ids: Vec<NodeId> = app
        .node_ids()
        .into_iter()
        .filter(|id| id.is_local() || app.node_live(id))
        .collect();

    let mut side_items: Vec<El<'a>> = Vec::new();
    if node_ids.len() > 1 {
        side_items.push(
            container(semi("Nodes", T_META, FG_3))
                .padding([SP1, SP2])
                .into(),
        );
        for id in node_ids {
            let active = id == form.node;
            let host = app.node_host(&id);
            let bg = if active { OVERLAY } else { Color::TRANSPARENT };
            let border_c = if active { LINE_2 } else { Color::TRANSPARENT };
            let text_c = if active { FG } else { FG_2 };
            let item: El<'a> = iced::widget::button(
                row![if active {
                    semi(host, T_META, text_c)
                } else {
                    t(host, T_META, text_c)
                }]
                .padding([SP1, SP2])
                .width(Length::Fill),
            )
            .padding(0)
            .width(Length::Fill)
            .style(move |_, s| iced::widget::button::Style {
                background: Some(iced::Background::Color(
                    if matches!(s, iced::widget::button::Status::Hovered) && !active {
                        theme::HOVER
                    } else {
                        bg
                    },
                )),
                border: components::edge(border_c, theme::R_S),
                ..Default::default()
            })
            .on_press(f(FleetMsg::ProjectNode(id)))
            .into();
            side_items.push(item);
        }
        side_items.push(container(space::horizontal()).height(SP2).into());
    }

    side_items.push(
        container(semi("Places", T_META, FG_3))
            .padding([SP1, SP2])
            .into(),
    );
    for (label, target) in [("Home (~)", "~"), ("Projects", "~/projects")] {
        let item: El<'a> = iced::widget::button(
            row![
                components::icon(components::ICON_FOLDER, 13.0, FG_3),
                t(label.to_string(), T_META, FG_2),
            ]
            .spacing(SP_S)
            .align_y(Alignment::Center)
            .padding([SP1, SP2])
            .width(Length::Fill),
        )
        .padding(0)
        .width(Length::Fill)
        .style(|_, s| iced::widget::button::Style {
            background: matches!(s, iced::widget::button::Status::Hovered)
                .then_some(iced::Background::Color(theme::HOVER)),
            border: components::edge(Color::TRANSPARENT, theme::R_S),
            ..Default::default()
        })
        .on_press(f(FleetMsg::ProjectRemoteBrowse(target.to_string())))
        .into();
        side_items.push(item);
    }

    let sidebar = container(column(side_items).spacing(2.0))
        .width(EXPLORER_SIDEBAR_W)
        .padding(SP2)
        .style(|_| container::Style {
            background: Some(iced::Background::Color(RAISED)),
            ..Default::default()
        });

    let mut path_bar = row![input("~/projects", &form.path_input, true)
        .id(PROJECT_NAME_INPUT)
        .on_input(|s| Msg::Fleet(FleetMsg::ProjectParent(s)))
        .on_submit(f(FleetMsg::ProjectPathSubmit))
        .width(Length::Fill),]
    .spacing(SP2)
    .align_y(Alignment::Center);
    if let Some(up) = &form.browser.parent {
        path_bar = path_bar.push(btn(
            "Up",
            Kind::Normal,
            false,
            None,
            f(FleetMsg::ProjectRemoteBrowse(up.clone())),
        ));
    }
    path_bar = path_bar.push(new_folder_btn(f(FleetMsg::ProjectNewFolderToggle(
        form.new_folder.is_none(),
    ))));

    let mut right_items: Vec<El<'a>> = vec![path_bar.into()];

    if let Some(nf) = &form.new_folder {
        let nf_bar = container(
            row![
                components::icon(components::ICON_PLUS, theme::ICON_BTN_S, FG_2),
                input("Folder name…", nf, true)
                    .id(PROJECT_NEW_FOLDER_INPUT)
                    .on_input(|s| Msg::Fleet(FleetMsg::ProjectNewFolderName(s)))
                    .on_submit(f(FleetMsg::ProjectNewFolderCreate))
                    .width(Length::Fill),
                btn(
                    "Create",
                    Kind::Primary,
                    true,
                    None,
                    f(FleetMsg::ProjectNewFolderCreate),
                ),
                btn(
                    "Cancel",
                    Kind::Quiet,
                    true,
                    None,
                    f(FleetMsg::ProjectNewFolderToggle(false)),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        )
        .padding(SP2)
        .style(|_| components::surface(RAISED, LINE_2, R_M));
        right_items.push(nf_bar.into());
    }

    if let Some(err) = form.error.as_ref().or(form.browser.error.as_ref()) {
        right_items.push(node_word(err.clone(), NodeTone::Err).into());
    }

    right_items.push(browser_rows(app, form));
    let right_pane = column(right_items).spacing(SP2).padding(SP3);

    let split = row![sidebar, components::vline(), right_pane].height(Length::Shrink);
    let body = column![back, components::boxed_list(vec![split.into()])].spacing(SP3);

    let current_path = if !form.browser.path.is_empty() {
        tilde_remote(&form.browser.path, &form.node)
    } else {
        form.path_input.trim().to_string()
    };
    let can_submit = !current_path.is_empty();
    let submit_label = if app.has_fleet() {
        format!("Open on {}", app.node_host(&form.node))
    } else {
        "Open project".to_string()
    };
    let open_btn = btn(
        &submit_label,
        Kind::Primary,
        false,
        Some("Enter"),
        f(FleetMsg::ProjectCreateSubmit),
    )
    .on_press_maybe(can_submit.then(|| f(FleetMsg::ProjectCreateSubmit)));

    let foot = row![
        hints(&[("Esc", "back")]),
        space::horizontal(),
        t(current_path, T_META, FG_3).font(MONO),
        open_btn,
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    frame(
        "Add project".into(),
        true,
        body.into(),
        foot.into(),
        ADD_PROJECT_W,
    )
}
