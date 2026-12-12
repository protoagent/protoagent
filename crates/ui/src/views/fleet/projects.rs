//! The two-step Projects dialog: pick a project, or create one.

use super::*;
use iced::widget::column;

/// Width of the two-step Projects dialog (matches `new_session`).
pub(super) const PROJECTS_DIALOG_W: f32 = 560.0;
/// Cap on the project list height so actions and footer stay on screen with multiple nodes.
pub(super) const PROJECTS_LIST_MAX_H: f32 = 320.0;
/// Cap on the inline remote folder browser list.
pub(super) const REMOTE_BROWSER_MAX_H: f32 = 180.0;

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

/// The two-step Projects dialog (Ctrl Shift N / Cmd Shift N): list + browse + create.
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
            t("Add / create project", T_BODY, FG),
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
        hints(&[("↑↓", "select"), ("Tab", "add / create")]),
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

/// Step 2 of the Projects dialog: create a new folder (local or remote), optional `git init`,
/// and open it; remote nodes also have an inline folder browser (`Request::ListDirs`).
pub(super) fn projects_create<'a>(app: &'a App, form: &'a NewProjectForm) -> El<'a> {
    let f = Msg::Fleet;
    let back = iced::widget::button(
        row![t("‹", T_TITLE, FG_3), semi("All projects", T_BODY, FG_2)]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding(0)
    .style(|_, _| iced::widget::button::Style::default())
    .on_press(f(FleetMsg::ProjectsCreateStep(false)));

    let parent_shown = tilde_remote(&form.parent, &form.node);
    let mut name_col = column![input("my-service", &form.name, false)
        .id(PROJECT_NAME_INPUT)
        .on_input(|s| Msg::Fleet(FleetMsg::ProjectName(s)))
        .on_submit(f(FleetMsg::ProjectCreateSubmit)),]
    .spacing(SP1)
    .width(Length::Fill);
    if !form.name.trim().is_empty() && !parent_shown.trim().is_empty() {
        let base = parent_shown.trim_end_matches('/');
        name_col =
            name_col.push(t(format!("→ {base}/{}", form.name.trim()), T_META, FG_3).font(MONO));
    }

    let mut card = column![row![
        container(semi("Mode", T_META, FG)).width(SETUP_LABEL_W),
        components::seg(vec![
            (
                "Open existing".into(),
                !form.create_new,
                f(FleetMsg::ProjectMode(false)),
            ),
            (
                "Create new".into(),
                form.create_new,
                f(FleetMsg::ProjectMode(true)),
            ),
        ]),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)]
    .spacing(SP3);
    if app.has_fleet() {
        let opts: Vec<(String, bool, Msg)> = app
            .node_ids()
            .into_iter()
            .filter(|id| id.is_local() || app.node_live(id))
            .map(|id| {
                let label = app.node_host(&id);
                let on = id == form.node;
                (label, on, f(FleetMsg::ProjectNode(id)))
            })
            .collect();
        if opts.len() > 1 {
            card = card.push(
                row![
                    container(semi("Node", T_META, FG)).width(SETUP_LABEL_W),
                    components::seg(opts),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            );
        }
    }

    let loc_label = if form.create_new {
        "Location"
    } else {
        "Folder"
    };
    let mut loc_input = input("~/projects", &parent_shown, true)
        .on_input(|s| Msg::Fleet(FleetMsg::ProjectParent(s)))
        .on_submit(f(FleetMsg::ProjectCreateSubmit))
        .width(Length::Fill);
    if !form.create_new {
        loc_input = loc_input.id(PROJECT_NAME_INPUT);
    }
    card = card.push(
        row![
            container(semi(loc_label, T_META, FG)).width(SETUP_LABEL_W),
            loc_input,
            folder_btn("Browse…", f(FleetMsg::ProjectBrowseParent)),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    );

    if let Some(b) = &form.browser {
        let mut brow_head = row![
            t(tilde_remote(&b.path, &form.node), T_META, FG_2).font(MONO),
            space::horizontal(),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);
        if let Some(up) = &b.parent {
            brow_head = brow_head.push(btn(
                "Up",
                Kind::Quiet,
                true,
                None,
                f(FleetMsg::ProjectRemoteBrowse(up.clone())),
            ));
        }
        brow_head = brow_head.push(btn(
            "Close",
            Kind::Quiet,
            true,
            None,
            f(FleetMsg::ProjectRemoteClose),
        ));

        let mut brow_col = column![brow_head].spacing(SP2);
        if let Some(err) = &b.error {
            brow_col = brow_col.push(node_word(err.clone(), NodeTone::Err));
        } else if b.loading && b.dirs.is_empty() {
            brow_col = brow_col.push(t("Loading folders…", T_META, FG_3));
        } else {
            let mut dir_rows: Vec<El> = Vec::new();
            let base = b.path.trim_end_matches('/');
            for d in &b.dirs {
                let next = if base.is_empty() {
                    format!("/{d}")
                } else {
                    format!("{base}/{d}")
                };
                dir_rows.push(
                    area(
                        row![
                            components::icon(components::ICON_FOLDER, theme::ICON_BTN_S, FG_3),
                            t(d.clone(), T_BODY, FG),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center)
                        .padding([SP1, SP2]),
                        false,
                        f(FleetMsg::ProjectRemoteBrowse(next)),
                    )
                    .width(Length::Fill)
                    .into(),
                );
            }
            if dir_rows.is_empty() {
                dir_rows.push(
                    container(t("No subfolders here", T_META, FG_3))
                        .padding(SP2)
                        .into(),
                );
            }
            let dirs_el: El = if dir_rows.len() > 5 {
                container(components::scroll(components::boxed_list(dir_rows)))
                    .height(REMOTE_BROWSER_MAX_H)
                    .into()
            } else {
                components::boxed_list(dir_rows)
            };
            brow_col = brow_col.push(dirs_el);
            brow_col = brow_col.push(
                row![
                    btn(
                        if form.create_new {
                            "Use as parent"
                        } else {
                            "Select folder"
                        },
                        Kind::Normal,
                        true,
                        None,
                        f(FleetMsg::ProjectRemotePickParent(b.path.clone())),
                    ),
                    btn(
                        "Open as project",
                        Kind::Quiet,
                        true,
                        None,
                        f(FleetMsg::ProjectRemoteOpenFolder(b.path.clone())),
                    ),
                ]
                .spacing(SP2),
            );
        }
        card = card.push(boxed(brow_col, RAISED, LINE_2, R_M).padding(SP2));
    }

    if form.create_new {
        card = card
            .push(
                row![
                    container(semi("Name", T_META, FG_3)).width(SETUP_LABEL_W),
                    name_col,
                ]
                .spacing(SP2)
                .align_y(Alignment::Start),
            )
            .push(
                row![
                    container(semi("Description", T_META, FG_3)).width(SETUP_LABEL_W),
                    input("Optional short note", &form.desc, false)
                        .on_input(|s| Msg::Fleet(FleetMsg::ProjectDesc(s)))
                        .on_submit(f(FleetMsg::ProjectCreateSubmit))
                        .width(Length::Fill),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            )
            .push(
                row![
                    container(semi("Git repo", T_META, FG_3)).width(SETUP_LABEL_W),
                    components::seg(vec![
                        (
                            "Init git".into(),
                            form.init_git,
                            f(FleetMsg::ProjectInitGit(true))
                        ),
                        (
                            "None".into(),
                            !form.init_git,
                            f(FleetMsg::ProjectInitGit(false))
                        ),
                    ]),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            );
    }

    if let Some(err) = &form.error {
        card = card.push(node_word(err.clone(), NodeTone::Err));
    }

    let body = column![
        back,
        components::boxed_list(vec![container(card).padding(SP3).into()]),
    ]
    .spacing(SP3);

    let can_submit = if form.create_new {
        !form.parent.trim().is_empty() && !form.name.trim().is_empty()
    } else {
        !form.parent.trim().is_empty()
    };
    let submit_label = if form.create_new {
        "Create & open".to_string()
    } else if app.has_fleet() {
        format!("Open on {}", app.node_host(&form.node))
    } else {
        "Open project".to_string()
    };
    let create_btn = btn(
        &submit_label,
        Kind::Primary,
        false,
        Some("Enter"),
        f(FleetMsg::ProjectCreateSubmit),
    )
    .on_press_maybe(can_submit.then(|| f(FleetMsg::ProjectCreateSubmit)));

    let foot = row![hints(&[("Esc", "back")]), space::horizontal(), create_btn,]
        .align_y(Alignment::Center);
    frame(
        "Add project".into(),
        true,
        body.into(),
        foot.into(),
        PROJECTS_DIALOG_W,
    )
}
