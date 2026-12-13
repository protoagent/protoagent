//! The browser's chrome around the listing: toolbar, node picker, breadcrumbs, filter row,
//! the action bar for a selection and the status footer.

use super::*;
use iced::widget::row;

pub(in crate::views) fn toolbar(app: &App) -> El<'_> {
    let f = &app.files;
    let m = &f.model;
    let compact = f.editor.has_tabs();
    // with a fleet the node is a choice; alone, a remote node still names itself
    let node_badge: El = if app.has_fleet() && !compact {
        node_picker(app)
    } else if f.node.is_local() {
        space::horizontal().width(0).into()
    } else {
        boxed(
            t(format!("@{}", app.node_host(&f.node)), T_CAP, FG_2),
            RAISED,
            LINE,
            R_S,
        )
        .padding([1.0, SP2])
        .into()
    };

    let mode_btn = |mode: ViewMode, svg: &'static str| -> El<'_> {
        let active = m.view == mode;
        let bg = if active { RAISED } else { CANVAS };
        let border = if active { LINE_2 } else { CANVAS };
        let fg = if active { FG } else { FG_3 };
        button(container(icon(svg, 14.0, fg)).center(24))
            .padding(0)
            .style(move |_, _| button::Style {
                background: Some(bg.into()),
                border: edge(border, R_S),
                ..Default::default()
            })
            .on_press(Msg::Files(FilesMsg::SetView(mode)))
            .into()
    };

    let mut bar = Row::new()
        .spacing(SP1)
        .align_y(Alignment::Center)
        .push(icon(ICON_FOLDER, 14.0, FG_2))
        .push(semi("Files", T_BODY, FG))
        .push(node_badge)
        .push(space::horizontal());
    if compact {
        bar = bar
            .push(mode_btn(ViewMode::Table, ICON_VIEW_TABLE))
            .push(mode_btn(ViewMode::Tree, ICON_VIEW_TREE));
    } else {
        bar = bar
            .push(mode_btn(ViewMode::Table, ICON_VIEW_TABLE))
            .push(mode_btn(ViewMode::Tree, ICON_VIEW_TREE))
            .push(mode_btn(ViewMode::Grid, ICON_VIEW_GRID))
            .push(mode_btn(ViewMode::Columns, ICON_VIEW_COLS));
    }
    bar = bar
        .push(icon_btn(
            ICON_SEARCH,
            Kind::Quiet,
            Msg::Files(FilesMsg::OpenProjectSearch),
        ))
        .push(icon_btn(
            ICON_EDIT,
            Kind::Quiet,
            Msg::Files(FilesMsg::PromptNewFile),
        ))
        .push(icon_btn(
            ICON_PLUS,
            Kind::Quiet,
            Msg::Files(FilesMsg::PromptNewFolder),
        ))
        .push(icon_btn(ICON_UP, Kind::Quiet, Msg::Files(FilesMsg::Up)))
        .push(icon_btn(
            ICON_RESTART,
            Kind::Quiet,
            Msg::Files(FilesMsg::Refresh),
        ));
    if !compact {
        bar = bar.push(icon_btn(
            ICON_CLOSE,
            Kind::Quiet,
            Msg::Files(FilesMsg::Close),
        ));
    }

    container(bar)
        .padding([SP1, SP2])
        .height(34.0)
        .align_y(Alignment::Center)
        .into()
}

/// A node of the fleet in the browser's node picker.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::views) struct NodeChoice {
    id: crate::NodeId,
    host: String,
}

impl std::fmt::Display for NodeChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.host)
    }
}

/// Which node the browser lists: picking another reopens it there.
pub(in crate::views) fn node_picker(app: &App) -> El<'_> {
    let choices: Vec<NodeChoice> = app
        .node_ids()
        .into_iter()
        .map(|id| NodeChoice {
            host: app.node_host(&id),
            id,
        })
        .collect();
    let on = choices.iter().find(|c| c.id == app.files.node).cloned();
    iced::widget::pick_list(choices, on, |c| Msg::Files(FilesMsg::OpenNode(c.id)))
        .text_size(T_META)
        .padding([2.0, SP2])
        .style(|_, s| components::picker_style(s))
        .into()
}

pub(in crate::views) fn breadcrumbs_bar(app: &App) -> El<'_> {
    let crumbs = app.files.model.breadcrumbs();
    let mut r = Row::new().spacing(SP1).align_y(Alignment::Center);
    let last = crumbs.len().saturating_sub(1);
    for (idx, c) in crumbs.into_iter().enumerate() {
        if idx > 0 {
            r = r.push(t("/", T_META, FG_3));
        }
        let color = if idx == last { FG } else { FG_2 };
        let path = c.path;
        let seg = mouse_area(t(c.label, T_META, color))
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(Msg::Files(FilesMsg::Navigate(path)));
        r = r.push(seg);
    }
    container(scrollable(r).direction(scrollable::Direction::Horizontal(
        scrollable::Scrollbar::new().width(2).scroller_width(2),
    )))
    .padding([SP1, SP2])
    .width(Length::Fill)
    .into()
}

pub(in crate::views) fn filter_row(app: &App) -> El<'_> {
    let m = &app.files.model;
    let input = text_input("Filter files…", &m.filter)
        .on_input(|s| Msg::Files(FilesMsg::Filter(s)))
        .size(T_META)
        .padding([4.0, SP2])
        .width(Length::Fill);

    let hidden_fg = if m.show_hidden { FG } else { FG_3 };
    let hidden_bg = if m.show_hidden { RAISED } else { CANVAS };
    let hidden_btn = button(
        row![
            icon(ICON_EYE, 13.0, hidden_fg),
            t("Hidden", T_CAP, hidden_fg)
        ]
        .spacing(SP1)
        .align_y(Alignment::Center),
    )
    .padding([3.0, SP2])
    .style(move |_, _| button::Style {
        background: Some(hidden_bg.into()),
        border: edge(if m.show_hidden { LINE_2 } else { LINE }, R_S),
        ..Default::default()
    })
    .on_press(Msg::Files(FilesMsg::ToggleHidden));

    container(
        row![input, hidden_btn]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .height(H_CTL + SP1)
    .align_y(Alignment::Center)
    .into()
}

pub(in crate::views) fn inline_action_bar(app: &App) -> El<'_> {
    let Some(action) = &app.files.inline else {
        return space::horizontal().width(0).into();
    };
    let bar: El = match action {
        InlineAction::NewFile { name } => row![
            text_input("New file name…", name)
                .on_input(|s| Msg::Files(FilesMsg::InlineInput(s)))
                .on_submit(Msg::Files(FilesMsg::InlineSubmit))
                .size(T_META)
                .padding([4.0, SP2])
                .width(Length::Fill),
            btn(
                "Create",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::InlineSubmit)
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InlineCancel)
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into(),
        InlineAction::NewFolder { name } => row![
            text_input("New folder name…", name)
                .on_input(|s| Msg::Files(FilesMsg::InlineInput(s)))
                .on_submit(Msg::Files(FilesMsg::InlineSubmit))
                .size(T_META)
                .padding([4.0, SP2])
                .width(Length::Fill),
            btn(
                "Create",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::InlineSubmit)
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InlineCancel)
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into(),
        InlineAction::Rename { name, .. } => row![
            text_input("New name…", name)
                .on_input(|s| Msg::Files(FilesMsg::InlineInput(s)))
                .on_submit(Msg::Files(FilesMsg::InlineSubmit))
                .size(T_META)
                .padding([4.0, SP2])
                .width(Length::Fill),
            btn(
                "Rename",
                Kind::Primary,
                false,
                None,
                Msg::Files(FilesMsg::InlineSubmit)
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InlineCancel)
            ),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into(),
        InlineAction::ConfirmDelete { name, is_dir, .. } => {
            let prompt = if *is_dir {
                format!("Delete folder \"{name}\" and contents?")
            } else {
                format!("Delete \"{name}\"?")
            };
            row![
                components::fit(prompt, T_META, FG, theme::SANS),
                btn(
                    "Delete",
                    Kind::Primary,
                    false,
                    None,
                    Msg::Files(FilesMsg::InlineSubmit)
                ),
                btn(
                    "Cancel",
                    Kind::Quiet,
                    false,
                    None,
                    Msg::Files(FilesMsg::InlineCancel)
                ),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .into()
        }
    };
    container(bar)
        .padding([SP1, SP2])
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE, 0.0))
        .into()
}

pub(in crate::views) fn status_footer(app: &App) -> El<'_> {
    let m = &app.files.model;
    let visible = m.visible_entries(&m.cwd).len();
    let total = m.cache.get_ready(&m.cwd).map_or(0, |d| d.total);
    let truncated = m.cache.get_ready(&m.cwd).is_some_and(|d| d.truncated);
    let sel = m.selection.len();

    let summary = if sel > 0 {
        format!("{visible} / {total} items · {sel} selected")
    } else {
        format!("{visible} / {total} items")
    };

    let mut r = row![t(summary, T_CAP, FG_3), space::horizontal()]
        .spacing(SP2)
        .align_y(Alignment::Center);

    if sel > 0 && !app.files.editor.has_tabs() {
        if let Some(first) = m.selection.iter().next().cloned() {
            r = r.push(btn(
                "Copy path",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::CopyPath(first.clone())),
            ));
            r = r.push(btn(
                "→ Session",
                Kind::Quiet,
                false,
                None,
                Msg::Files(FilesMsg::InsertIntoSession(first)),
            ));
        }
    }
    if truncated {
        r = r.push(btn(
            "Load more",
            Kind::Quiet,
            false,
            None,
            Msg::Files(FilesMsg::LoadMore),
        ));
    }
    container(r).padding([SP1, SP2]).width(Length::Fill).into()
}

// ═══ Mode 1: Table ═══
