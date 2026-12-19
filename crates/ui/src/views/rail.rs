use super::*;
use crate::data::SessionState;
use crate::{DragMsg, NodeId};
use components::{area, fit, label, semi, session_row, state_mark, t, Kind, RowCtx, Var};
use iced::widget::{column, mouse_area, Stack};
use iced::{Background, Color};
use protoagent_ui_lib::model::{needs_me as attention, state_since, Need};
use theme::{FG, FG_2, FG_3, HOVER, H_ROW_C, R_M, SANS_SEMI, SP1, SP2, SP3, SP4, T_BODY, T_META};

// ═══ rail: one tree, project → its sessions (docs/ui/mockup/b4.html) ═══

/// Attention items across `cards` together with a per-project `(top_state, count)` summary.
pub(super) struct AttentionData {
    pub items: Vec<(NeedKey, SessionState)>,
    pub by_project: std::collections::HashMap<ProjectKey, (SessionState, usize)>,
}

/// Computes SYSTEM.md §5 attention items and per-project badge summaries in a single pass.
pub(super) fn compute_attention(app: &App, cards: &[&HomeCard]) -> AttentionData {
    let mut need: Vec<(ProjectKey, NeedKey, SessionState, &str)> = Vec::new();
    // an unreachable node's last known question cannot be answered now (fleet decision 3)
    for (node, n) in app.nodes.iter().filter(|(id, _)| app.fl.fleet.live(id)) {
        for c in cards.iter().filter(|c| c.node == *node) {
            let all: Vec<(&str, SessionState, &str)> = c
                .assignments
                .iter()
                .map(|a| {
                    let info = n.live.info_of(&a.id);
                    (
                        a.id.as_str(),
                        data::session_state(info, n.live.review.contains(&a.id)),
                        state_since(info),
                    )
                })
                .collect();
            let project = c.key();
            // shortcut: runs come with a loaded project (`ProjectState::runs`), so a gate of a
            // project never opened in this window is not counted; a fleet-wide runs list fixes it
            let runs = app.states.get(&project).map_or(&[][..], |p| &p.runs);
            for (item, st, since) in attention(&all, runs, &n.seen_ready) {
                let k = match item {
                    Need::Session(id) => NeedKey::Session(project.session(id)),
                    Need::Run(id) => NeedKey::Run(project.clone(), id.to_string()),
                };
                need.push((project.clone(), k, st, since));
            }
        }
    }
    // the projects' lists, each in `attention` order, merged by the same key (the sort is stable)
    need.sort_by_key(|(_, _, st, since)| (*st, since.is_empty(), *since));
    let mut by_project: std::collections::HashMap<ProjectKey, (SessionState, usize)> =
        std::collections::HashMap::new();
    let mut items = Vec::with_capacity(need.len());
    for (project, k, st, _) in need {
        by_project
            .entry(project)
            .and_modify(|(_, count)| *count += 1)
            .or_insert((st, 1));
        items.push((k, st));
    }
    AttentionData { items, by_project }
}

/// SYSTEM.md §5 attention set of the sessions in `cards` and the runs of their loaded
/// projects, most urgent first. Each node's live state and `seen_ready` judge its own sessions.
pub(super) fn needs_me(app: &App, cards: &[&HomeCard]) -> Vec<(NeedKey, SessionState)> {
    compute_attention(app, cards).items
}

/// Sessions per state of a `needs_me` list, in attention order, empty states left out.
pub(super) fn tally<K>(nm: &[(K, SessionState)]) -> Vec<(SessionState, usize)> {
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

pub(super) fn rail<'a>(app: &'a App, frame: &super::FrameData<'a>) -> El<'a> {
    let cards = &frame.cards;
    let open_map = open_groups(&app.ws);
    let current = app
        .current_project()
        .or_else(|| app.selected.as_ref().map(|(p, _)| p.clone()));
    // the session the rail highlights: the focused pane in the terminal, else the selection
    let active = match app.screen {
        Screen::Terminal => app.ws.focused_key(),
        _ => app.selected.as_ref().map(|(_, s)| s),
    };

    let mut tree = Column::new().spacing(SP2);
    // open Settings is a tab of the rail, like in Warp
    if matches!(app.screen, Screen::Settings(_)) {
        let head = row![
            components::icon(components::ICON_GEAR, theme::ICON_BTN_S, FG_2),
            semi("Settings", T_BODY, FG),
            space::horizontal(),
            components::icon_btn_s(
                components::ICON_CLOSE,
                Kind::Quiet,
                Msg::Modal(ModalMsg::CloseSettings)
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .padding(Padding::from([SP1, SP3]));
        tree = tree.push(area(head, true, Msg::Noop).width(Length::Fill));
    }
    // numbers run through collapsed projects too: same as `data::flat_sessions`
    let mut n = 0usize;
    // with a fleet: node → project → session, this machine first (FLEET-DESIGN decision 1)
    let groups: Vec<Option<NodeId>> = match app.has_fleet() {
        true => app.node_ids().into_iter().map(Some).collect(),
        false => vec![None],
    };
    for node in groups {
        let mut projects: Vec<El> = Vec::new();
        for c in cards
            .iter()
            .filter(|c| node.as_ref().is_none_or(|id| c.node == *id))
        {
            let key = c.key();
            // Settings: projects without sessions leave the rail; the open and pinned ones stay
            let kept = current.as_ref() == Some(&key) || app.rail.pinned.contains(&key);
            if app.prefs.hide_empty && c.assignments.is_empty() && !kept {
                continue;
            }
            let open = !app.rail.collapsed.contains(&key);
            let sessions = data::ordered(&c.assignments, app.rail.order.get(&key));
            let mut group = Column::new().spacing(ROW_GAP).push(project_header(
                app,
                c,
                open,
                current.as_ref() == Some(&key),
                &frame.attention.by_project,
                &open_map,
            ));
            for a in sessions {
                if open {
                    let s = key.session(&a.id);
                    let on = active == Some(&s) || app.rail.drag.sess.as_ref() == Some(&s);
                    group = group.push(rail_row(app, c, a, n, on, &open_map));
                }
                n += 1;
            }
            if open && c.assignments.is_empty() {
                group = group.push(
                    container(t("no sessions · + to start one", T_META, FG_3))
                        .padding(Padding::from([SP1, SP3]).left(SP4 + SP4)),
                );
            }
            // a project is an outlined card on the darker rail
            projects.push(
                container(group)
                    .padding(SP1)
                    .style(|_| components::surface(theme::CANVAS, theme::LINE, theme::R_L))
                    .into(),
            );
        }
        let Some(id) = node else {
            // no fleet: the B4 rail as it was, projects straight in the tree, Files above them
            tree = tree
                .push(files_row(app, &NodeId::local(), &open_map))
                .extend(projects);
            continue;
        };
        let lk = super::fleet::look(app, &id);
        let on = app.screen == Screen::Node(id.clone());
        let head = components::node_header(
            &app.node_host(&id),
            super::fleet::node_glyph(app, &id, theme::ICON_BTN_S, FG_2),
            lk.tone,
            lk.why,
            !lk.live,
            on,
            Msg::Fleet(crate::FleetMsg::Open(id.clone())),
            !app.rail.folded_nodes.contains(&id),
            Msg::Fleet(crate::FleetMsg::Fold(id.clone())),
        );
        // project cards sit flush under the node header: the card frame is the indent
        if app.rail.folded_nodes.contains(&id) {
            tree = tree.push(head);
        } else {
            let body = Column::new()
                .spacing(SP2)
                .push(files_row(app, &id, &open_map))
                .extend(projects);
            tree = tree.push(column![head, super::fleet::dim(body.into(), !lk.live)]);
        }
        tree = tree.push(components::hline());
    }
    if app.has_fleet() {
        let add = container(t("+ Add node", T_META, FG_3))
            .height(H_ROW_C)
            .padding(Padding::from([0.0, SP2]).left(SP4))
            .align_y(Alignment::Center);
        let add = area(add, false, Msg::Fleet(crate::FleetMsg::AddOpen));
        tree = tree.push(add.width(Length::Fill));
    }

    let head = row![
        label("Workspace"),
        space::horizontal(),
        components::icon_btn_s(
            components::ICON_PLUS,
            Kind::Quiet,
            Msg::Fleet(crate::FleetMsg::ProjectsOpen),
        ),
    ]
    .align_y(Alignment::Center)
    .padding(Padding {
        top: SP3,
        right: SP3,
        bottom: SP1,
        left: SP4,
    });
    let running: usize = app.nodes.values().map(|n| n.home.running()).sum();
    let foot = row![t(format!("{} running", running), T_META, FG_3)]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .padding([SP2, SP4]);

    container(column![
        head,
        container(components::scroll(
            // right: SP_S plus the scrollbar's 2 px margin match the SP2 on the left
            container(tree).padding(Padding::from([0.0, SP2]).right(theme::SP_S).bottom(SP2))
        ))
        .height(Length::Fill),
        components::hline(),
        foot,
    ])
    .width(app.layout.rail_w)
    .height(Length::Fill)
    .into()
}

/// The node's file browser under its name: opens the browser's workspace tab on that node.
/// Selected while that tab is focused on this node; open, it shows its group's number.
fn files_row<'a>(app: &'a App, id: &NodeId, groups: &OpenGroups<'_>) -> El<'a> {
    let files = SessionKey::files();
    let here = app.files.node == *id;
    let on = here && app.screen == Screen::Terminal && app.ws.focused_key() == Some(&files);
    let fg = if on { FG } else { FG_2 };
    let r = row![
        components::icon(components::ICON_FOLDER, theme::ICON_BTN_S, fg),
        t("Files", T_BODY, fg),
        space::horizontal(),
    ]
    .push(here.then(|| open_mark(groups, &files)).flatten())
    .spacing(SP2)
    .align_y(Alignment::Center);
    let r = container(r)
        .height(H_ROW_C)
        .width(Length::Fill)
        .padding(Padding::from([0.0, SP3]))
        .align_y(Alignment::Center)
        .style(move |_| {
            let (bg, line) = match on {
                true => (theme::OVERLAY, SEL_LINE),
                false => (Color::TRANSPARENT, Color::TRANSPARENT),
            };
            components::surface(bg, line, theme::R_M)
        });
    area(r, false, Msg::Files(crate::FilesMsg::OpenNode(id.clone())))
        .width(Length::Fill)
        .into()
}

/// A bare glyph button for header controls; hidden when not hovered so the badge stays flush right.
fn glyph<'a>(svg: &'static str, shown: bool, m: Msg) -> El<'a> {
    if !shown {
        return space::horizontal().width(0).into();
    }
    components::icon_btn_s(svg, Kind::Quiet, m).into()
}

/// Project header: chevron, ★ name, needs-me badge (or the count when folded),
/// ☆ and + on hover; press-drag reorders, a click opens the project.
fn project_header<'a>(
    app: &'a App,
    c: &'a HomeCard,
    open: bool,
    current: bool,
    by_project: &std::collections::HashMap<ProjectKey, (SessionState, usize)>,
    groups: &OpenGroups<'_>,
) -> El<'a> {
    let key = c.key();
    let hover = app.rail.drag.proj_hover.as_ref() == Some(&key);
    let pinned = app.rail.pinned.contains(&key);
    let badge: El = match by_project.get(&key) {
        Some((top, count)) => row![state_mark(*top), semi(count.to_string(), T_META, FG)]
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
        area(
            container(components::chevron(open)).center_x(12),
            false,
            Msg::Session(SessionMsg::ToggleProject(key.clone()))
        ),
        fit(
            name,
            theme::T_TITLE,
            if current { FG } else { FG_2 },
            SANS_SEMI
        ),
        badge,
        if open {
            space::horizontal().width(0).into()
        } else {
            folded_marks(groups, c)
        },
        glyph(
            if pinned {
                components::ICON_STAR_ON
            } else {
                components::ICON_STAR
            },
            hover,
            Msg::Session(SessionMsg::PinProject(key.clone()))
        ),
        glyph(
            components::ICON_PLUS,
            hover,
            Msg::Session(SessionMsg::NewAdhoc {
                project: key.clone(),
                agent: app.launch.agent.clone(),
            })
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
    .interaction(if app.rail.drag.proj.is_some() {
        iced::mouse::Interaction::Grabbing
    } else {
        iced::mouse::Interaction::Pointer
    })
    .on_press(Msg::Drag(DragMsg::ProjPress(key.clone())))
    .on_release(Msg::Drag(DragMsg::ProjRelease(key.clone())))
    .on_enter(Msg::Drag(DragMsg::ProjEnter(key.clone())))
    .on_exit(Msg::Drag(DragMsg::ProjExit(key.clone())));
    // insertion line: the dragged project lands before this one
    let drop = app.rail.drag.proj_drop.as_ref() == Some(&key);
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

/// Space between rail rows: a tinted row never touches its neighbour.
const ROW_GAP: f32 = 4.0;
/// Frame of the selected rail row.
const SEL_LINE: Color = theme::LINE_2;

/// Compact session row; a press-drag reorders, a click opens its terminal.
fn rail_row<'a>(
    app: &'a App,
    c: &'a HomeCard,
    a: &'a Assignment,
    n: usize,
    on: bool,
    groups: &OpenGroups<'_>,
) -> El<'a> {
    let (key, live) = (c.key(), &app.node(&c.node).live);
    let info = live.info_of(&a.id);
    let v = adapt::session_view(
        a,
        info,
        data::session_state(info, live.review.contains(&a.id)),
        app.states.get(&key),
        None,
    );
    let (project, session) = (key.clone(), key.session(&a.id));
    let row = session_row(
        &v,
        Var::Compact,
        RowCtx {
            // the selection is drawn below, on top of a colour tag
            on: false,
            num: (n < 10).then_some(n),
            show_num: app.keys.digit_mods_held,
            // an open session shows its group's number at the right, inside the hover tint
            end: open_mark(groups, &session),
            right: app
                .prefs
                .rail_details
                .then(|| details(&v, &app.prefs))
                .flatten(),
            project: &c.name,
            // the row's own button never sees the press: the drag layer above takes it
            press: Msg::Noop,
            action: Msg::Noop,
            terminal: Msg::Noop,
        },
    );
    // no `interaction` unless dragging, so the row below keeps its hover tint and pointer
    let mut drag = mouse_area(space().width(Length::Fill).height(Length::Fill))
        .on_press(Msg::Drag(DragMsg::SessPress(session.clone())));
    // enter only while dragging: on every row the pointer crossed it ran an update and a view
    if app.rail.drag.sess.is_some() {
        drag = drag
            .on_enter(Msg::Drag(DragMsg::SessEnter {
                project: project.clone(),
                session: session.clone(),
            }))
            .interaction(iced::mouse::Interaction::Grabbing);
    }
    drag = drag.on_release(Msg::Drag(DragMsg::SessRelease {
        project,
        session: session.clone(),
    }));
    // a double click keeps the session open: it stops being the preview
    drag = drag.on_double_click(Msg::Session(SessionMsg::OpenTerminal {
        project: c.key(),
        session: session.clone(),
    }));
    let at = (session.clone(), crate::app::MenuAt::Rail);
    drag = drag.on_right_press(Msg::View(ViewMsg::RowMenu(Some(at.clone()))));
    // the menu needs the loaded project; the rail's copy of a remote one has no state yet
    let menu = (app.rail.row_menu.as_ref() == Some(&at))
        .then(|| app.find(&session))
        .flatten()
        .map(|(p, a)| {
            super::project::row_menu(
                p,
                a,
                &a.effective_status(&p.daemon_status),
                app.tab_color(&session),
                true,
                app.node_ids().len() > 1,
            )
        });
    // a colour tag keeps its tint when selected; the selection is a frame around the row
    let tint = app.tab_color(&session).and_then(theme::tag_tint);
    let bg = match (tint, on) {
        (Some(c), _) => c,
        // the selected row steps above the project card
        (None, true) => theme::OVERLAY,
        (None, false) => Color::TRANSPARENT,
    };
    let line = if on { SEL_LINE } else { Color::TRANSPARENT };
    let row: El<'a> = container(row)
        .style(move |_| components::surface(bg, line, theme::R_M))
        .into();
    crate::w::popover(
        Stack::with_children([row, drag.into()]),
        menu,
        Msg::View(ViewMsg::RowMenu(None)),
    )
}

/// The rail row's second line, under the name: running subagents, and CPU / RAM only over the warn
/// line in settings. `None` when there is nothing to say: the row stays one line.
fn details<'a>(v: &components::SessionView, prefs: &crate::persist::Prefs) -> Option<El<'a>> {
    use super::terminal::{ram_gb, Heat};
    let mut parts: Vec<El<'a>> = Vec::new();
    // only the running ones: finished transcripts pile up into hundreds
    if let Some((a, _)) = v.sub.filter(|(a, _)| *a > 0) {
        parts.push(t(format!("↳ {a} agents"), T_META, FG_3).into());
    }
    let hot = |label: String, h: Heat| -> Option<El<'a>> {
        (h != Heat::Cool).then(|| t(label, T_META, h.color()).font(SANS_SEMI).into())
    };
    parts.extend(hot(
        format!("CPU {}", components::cpu_label(v.cpu)),
        Heat::of(v.cpu, prefs.cpu_warn),
    ));
    parts.extend(hot(v.ram.clone(), Heat::of(ram_gb(&v.ram), prefs.ram_warn)));
    if parts.is_empty() {
        return None;
    }
    // under the name: row padding + mark + gap
    let r = iced::widget::Row::with_children(parts)
        .spacing(SP2)
        .align_y(iced::Alignment::Center)
        .padding(iced::Padding {
            left: SP3 + theme::MARK + SP2,
            bottom: SP1,
            ..iced::Padding::ZERO
        });
    Some(r.into())
}

type OpenGroups<'a> = std::collections::HashMap<&'a SessionKey, (usize, bool)>;

/// Builds a map of open session -> `(1-based group index, is active tab)` once per frame.
/// Empty when fewer than 2 pane groups exist (single group shows no number).
fn open_groups(ws: &crate::workspace::Workspace) -> OpenGroups<'_> {
    let panes = ws.all_panes();
    if panes.len() < 2 {
        return OpenGroups::new();
    }
    let mut map = OpenGroups::new();
    for (idx, at) in panes.into_iter().enumerate() {
        let Some(grp) = ws.get(at) else { continue };
        let group_num = idx + 1;
        for (tab_idx, k) in grp.tabs.iter().enumerate() {
            map.insert(k, (group_num, grp.active == tab_idx));
        }
    }
    map
}

/// An open session's group number: bright while its tab is on screen.
fn open_mark<'a>(groups: &OpenGroups<'_>, session: &SessionKey) -> Option<El<'a>> {
    let &(n, shown) = groups.get(session)?;
    Some(group_mark(n, shown))
}

/// Where a session is open: its group's number (`Workspace::all_panes` order, from 1) and
/// whether its tab is the one shown there.
#[cfg(test)]
fn open_group(app: &App, session: &SessionKey) -> Option<(usize, bool)> {
    open_groups(&app.ws).get(session).copied()
}

/// The marks of a folded project's open sessions: one per group, bright when it shows one.
fn folded_marks<'a>(groups: &OpenGroups<'_>, c: &HomeCard) -> El<'a> {
    if groups.is_empty() {
        return row![].into();
    }
    let mut found = std::collections::BTreeMap::<usize, bool>::new();
    for a in &c.assignments {
        if let Some(&(n, shown)) = groups.get(&c.key().session(&a.id)) {
            *found.entry(n).or_default() |= shown;
        }
    }
    // each mark carries its own right gap
    row(found.into_iter().map(|(n, shown)| group_mark(n, shown))).into()
}

/// A group number in a box (`open_mark`): bright while that group shows the session.
fn group_mark<'a>(n: usize, shown: bool) -> El<'a> {
    let (fg, line) = if shown {
        (FG, theme::FG_3)
    } else {
        (FG_3, theme::LINE_2)
    };
    container(
        container(t(n.to_string(), T_META, fg))
            .center_x(18)
            .center_y(18)
            .style(move |_| components::surface(Color::TRANSPARENT, line, theme::R_S)),
    )
    .padding(Padding::ZERO.right(SP2))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState::*;

    #[test]
    fn tally_counts_in_attention_order() {
        let nm = [("a", Ready), ("b", Waiting), ("c", Error), ("d", Waiting)];
        assert_eq!(tally(&nm), [(Waiting, 2), (Error, 1), (Ready, 1)]);
        assert!(tally::<&str>(&[]).is_empty());
    }

    #[test]
    fn a_lone_group_shows_no_number() {
        let mut app = App::default();
        let p = ProjectKey::local("/p");
        let (a, b) = (SessionKey::local("a"), SessionKey::local("b"));
        app.ws.open(&p, &a, None);
        assert_eq!(open_group(&app, &a), None);
        app.ws
            .open(&p, &b, Some(iced::widget::pane_grid::Axis::Vertical));
        assert_eq!(open_group(&app, &a), Some((1, true)));
        assert_eq!(open_group(&app, &b), Some((2, true)));
    }
}
