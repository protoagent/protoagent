use super::*;
use crate::data::SessionState;
use crate::{DragMsg, NodeId};
use components::{area, fit, label, semi, state_mark, t, Kind, RowCtx};
use iced::widget::{column, mouse_area, Stack};
use iced::{Background, Color};
use protoagent_ui_lib::model::{needs_me as attention, state_since, Need};
use theme::{FG, FG_2, FG_3, HOVER, H_ROW_C, R_M, SANS_SEMI, SP1, SP2, SP3, SP4, T_BODY, T_META};

// ═══ rail: one tree, project → its sessions (docs/ui/mockup/b4.html) ═══

/// Attention items across `cards` together with a per-project `(top_state, count)` summary
/// and optional `NeedReason` metadata for ACP / pipeline attention reasons (`O4`).
pub(super) struct AttentionData {
    pub items: Vec<(NeedKey, SessionState)>,
    pub by_project: std::collections::HashMap<ProjectKey, (SessionState, usize)>,
    #[allow(dead_code)]
    pub reasons: std::collections::HashMap<NeedKey, protoagent_ui_lib::model::NeedReason>,
}

/// Scans the active tail of an open session's live feed for the current ACP attention reason.
///
/// Stops immediately at the end of a successful turn (`Item::TurnEnd { error: None, error_kind: None }`)
/// or when subsequent turn progress (`Item::User`, `Item::Text`, `Item::Tool`) supersedes an older
/// prompt/error so resolved elicitations, logins, and historical errors never stick in the inbox.
fn session_feed_need_reason(
    app: &App,
    session: &SessionKey,
) -> Option<protoagent_ui_lib::model::NeedReason> {
    let term = app.ws.terms.get(session)?;
    let shared = term.shared.lock().unwrap();
    let feed = shared.feed.lock().unwrap();
    feed_need_reason(&feed.feed().items)
}

/// Pure helper extracting any active ACP attention reason from the current turn (since the most
/// recent `Item::User`).
///
/// Scanning to `Item::User` (rather than stopping at `Item::Text`/`Item::Tool` or a cancel-ack
/// `TurnEnd { error: None, error_kind: None }`) keeps unanswered elicitations, auth prompts, and
/// `LoopAborted`/`BudgetExceeded` aborts visible until the user responds with a new turn.
fn feed_need_reason(
    items: &[protoagent_core::feed::Item],
) -> Option<protoagent_ui_lib::model::NeedReason> {
    use protoagent_core::feed::{Item, PermissionState};
    use protoagent_protocol::events::TurnErrorKind;
    use protoagent_ui_lib::model::NeedReason;
    for item in items.iter().rev() {
        match item {
            Item::Permission {
                state: PermissionState::Pending,
                ..
            } => return Some(NeedReason::PermissionRequest),
            Item::Elicitation {
                resolved: false, ..
            } => return Some(NeedReason::ElicitationRequest),
            Item::AuthRequired {
                resolved: false, ..
            } => return Some(NeedReason::AuthRequired),
            Item::TurnEnd {
                error_kind: Some(TurnErrorKind::LoopAborted),
                ..
            } => return Some(NeedReason::LoopAborted),
            Item::TurnEnd {
                error_kind: Some(TurnErrorKind::BudgetExceeded),
                ..
            } => return Some(NeedReason::BudgetExceeded),
            Item::Notice { text } if text.starts_with("Loop guard") => {
                return Some(NeedReason::LoopAborted);
            }
            Item::User { .. } => return None,
            _ => {}
        }
    }
    None
}

/// Computes SYSTEM.md §5 attention items and per-project badge summaries in a single pass.
pub(super) fn compute_attention(app: &App, cards: &[&HomeCard]) -> AttentionData {
    let mut need: Vec<(
        ProjectKey,
        NeedKey,
        SessionState,
        Option<protoagent_ui_lib::model::NeedReason>,
        &str,
    )> = Vec::new();
    // an unreachable node's last known question cannot be answered now (fleet decision 3)
    for (node, n) in app.nodes.iter().filter(|(id, _)| app.fl.fleet.live(id)) {
        for c in cards.iter().filter(|c| c.node == *node) {
            let project = c.key();
            let all: Vec<(&str, SessionState, &str)> = c
                .assignments
                .iter()
                .map(|a| {
                    let info = n.live.info_of(&a.id);
                    let mut st = data::session_state(info, n.live.review.contains(&a.id));
                    if !matches!(st, SessionState::Waiting | SessionState::Error) {
                        let sk = project.session(&a.id);
                        if let Some(reason) = session_feed_need_reason(app, &sk) {
                            st = reason.state();
                        }
                    }
                    (a.id.as_str(), st, state_since(info))
                })
                .collect();
            // shortcut: runs come with a loaded project (`ProjectState::runs`), so a gate of a
            // project never opened in this window is not counted; a fleet-wide runs list fixes it
            let runs = app.states.get(&project).map_or(&[][..], |p| &p.runs);
            for (item, st, since) in attention(&all, runs, &n.seen_ready) {
                let (k, reason) = match item {
                    Need::Session(id) => {
                        let sk = project.session(id);
                        let r = session_feed_need_reason(app, &sk);
                        (NeedKey::Session(sk), r)
                    }
                    Need::Run(id) => {
                        let r = runs
                            .iter()
                            .find(|run| run.id == id)
                            .and_then(protoagent_ui_lib::model::need_reason_for_run);
                        (NeedKey::Run(project.clone(), id.to_string()), r)
                    }
                };
                need.push((project.clone(), k, st, reason, since));
            }
        }
    }
    // the projects' lists, each in `attention` order, merged by the same key (the sort is stable)
    need.sort_by_key(|(_, _, st, _, since)| (*st, since.is_empty(), *since));
    let mut by_project: std::collections::HashMap<ProjectKey, (SessionState, usize)> =
        std::collections::HashMap::new();
    let mut reasons: std::collections::HashMap<NeedKey, protoagent_ui_lib::model::NeedReason> =
        std::collections::HashMap::new();
    let mut items = Vec::with_capacity(need.len());
    for (project, k, st, reason, _) in need {
        by_project
            .entry(project)
            .and_modify(|(_, count)| *count += 1)
            .or_insert((st, 1));
        if let Some(r) = reason {
            reasons.insert(k.clone(), r);
        }
        items.push((k, st));
    }
    AttentionData {
        items,
        by_project,
        reasons,
    }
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
    let shown_set: std::collections::HashSet<&SessionKey> = app.shown_sessions().collect();
    let current = app
        .current_project()
        .or_else(|| app.selected.as_ref().map(|(p, _)| p.clone()));
    // the session the rail highlights: the focused pane in the terminal, else the selection
    let active = match app.screen {
        Screen::Terminal => app.ws.focused_key(),
        _ => app.selected.as_ref().map(|(_, s)| s),
    };
    let focused_term = (app.screen == Screen::Terminal)
        .then(|| app.ws.focused_key())
        .flatten();

    let mut tree = Column::new().spacing(SP2);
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
                focused_term,
            ));
            let mut finished_runs: Vec<(Option<&protoagent_core::pipeline::Run>, &str)> =
                Vec::new();
            for entry in rail_entries(app, &key, sessions) {
                match entry {
                    RailEntry::Session(a) => {
                        if open {
                            let s = key.session(&a.id);
                            let presence =
                                row_presence(&s, active, app.rail.drag.sess.as_ref(), &shown_set);
                            group = group.push(rail_row(
                                app,
                                c,
                                a,
                                n,
                                presence,
                                &open_map,
                                focused_term,
                            ));
                        }
                        n += 1;
                    }
                    RailEntry::Run(run, run_id, steps) => {
                        let is_over = run.is_some_and(|r| {
                            matches!(
                                r.state,
                                protoagent_core::pipeline::RunState::Done
                                    | protoagent_core::pipeline::RunState::Aborted
                                    | protoagent_core::pipeline::RunState::Failed
                            )
                        });
                        if is_over {
                            finished_runs.push((run, run_id));
                            n += steps.len();
                            continue;
                        }
                        if open {
                            let expanded = app
                                .rail
                                .expanded_runs
                                .contains(&(key.clone(), run_id.to_string()));
                            let step_rows: Vec<El<'a>> = if expanded {
                                let start_n = n;
                                steps
                                    .iter()
                                    .enumerate()
                                    .map(|(i, a)| {
                                        let s = key.session(&a.id);
                                        let presence = row_presence(
                                            &s,
                                            active,
                                            app.rail.drag.sess.as_ref(),
                                            &shown_set,
                                        );
                                        rail_row(
                                            app,
                                            c,
                                            a,
                                            start_n + i,
                                            presence,
                                            &open_map,
                                            focused_term,
                                        )
                                    })
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            group = group.push(run_group(
                                app.states.get(&key),
                                &key,
                                run,
                                run_id,
                                steps.len(),
                                expanded,
                                step_rows,
                            ));
                        }
                        n += steps.len();
                    }
                }
            }
            if open {
                if let Some(&(first_run, first_id)) = finished_runs.first() {
                    let count = finished_runs.len();
                    let noun = if count == 1 {
                        "finished run"
                    } else {
                        "finished runs"
                    };
                    let open_msg = first_run.map_or_else(
                        || Msg::Session(SessionMsg::ToggleRun(key.clone(), first_id.to_string())),
                        |r| Msg::View(ViewMsg::OpenRun(key.clone(), r.id.clone())),
                    );
                    let clear_msg = if count == 1 {
                        Msg::Run(crate::app::RunMsg::DeleteOpen {
                            project: key.clone(),
                            run: first_id.to_string(),
                        })
                    } else {
                        Msg::Run(crate::app::RunMsg::ClearFinishedOpen {
                            project: key.clone(),
                            pipeline: None,
                            count,
                        })
                    };
                    let row_el: El<'a> = container(
                        container(
                            row![
                                area(
                                    fit(format!("{count} {noun}"), T_META, FG_3, theme::SANS),
                                    false,
                                    open_msg,
                                )
                                .width(Length::Fill),
                                area(t("Clear", T_META, FG_2), false, clear_msg.clone()),
                                components::icon_btn_s(
                                    components::ICON_TRASH,
                                    Kind::Quiet,
                                    clear_msg
                                ),
                            ]
                            .spacing(SP2)
                            .align_y(Alignment::Center),
                        )
                        .padding(Padding::from([SP1, SP2]))
                        .style(|_| components::surface(theme::RAISED, theme::LINE, theme::R_M)),
                    )
                    .padding(Padding::from([SP1, SP1]))
                    .width(Length::Fill)
                    .into();
                    group = group.push(row_el);
                }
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
                .push(files_row(
                    app,
                    &NodeId::local(),
                    &open_map,
                    &shown_set,
                    focused_term,
                ))
                .extend(projects);
            continue;
        };
        let lk = super::fleet::look(app, &id);
        let on = app.screen == Screen::Node(id.clone());
        let is_open = !app.rail.folded_nodes.contains(&id);
        let head = components::node_header(
            &app.node_host(&id),
            super::fleet::node_glyph(app, &id, theme::ICON_BTN_S, FG_2),
            lk.tone,
            lk.why,
            !lk.live,
            on,
            Msg::Fleet(crate::FleetMsg::Open(id.clone())),
            is_open,
            Msg::Fleet(crate::FleetMsg::Fold(id.clone())),
        );
        // project cards sit flush under the node header: the card frame is the indent
        if !is_open {
            tree = tree.push(head);
        } else {
            let body = Column::new()
                .spacing(SP2)
                .push(files_row(app, &id, &open_map, &shown_set, focused_term))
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
fn files_row<'a>(
    app: &'a App,
    id: &NodeId,
    groups: &OpenGroups<'_>,
    shown_set: &std::collections::HashSet<&SessionKey>,
    focused_term: Option<&SessionKey>,
) -> El<'a> {
    let files = SessionKey::files();
    let here = app.files.node == *id;
    let on = here && app.screen == Screen::Terminal && app.ws.focused_key() == Some(&files);
    let presence = if on {
        RowPresence::Focused
    } else if here && shown_set.contains(&files) {
        RowPresence::Shown
    } else {
        RowPresence::Idle
    };
    let st = row_style(presence);
    let fg = if presence == RowPresence::Idle {
        FG_2
    } else {
        FG
    };
    let title = if st.title_bold {
        semi("Files", T_BODY, fg)
    } else {
        t("Files", T_BODY, fg)
    };
    let r = row![
        components::icon(components::ICON_FILES, theme::ICON_BTN_S, fg),
        title,
        space::horizontal(),
    ]
    .push(
        here.then(|| open_mark(groups, &files, focused_term))
            .flatten(),
    )
    .spacing(SP2)
    .align_y(Alignment::Center);
    let r: El<'a> = container(r)
        .height(H_ROW_C)
        .width(Length::Fill)
        .padding(Padding::from([0.0, SP3]))
        .align_y(Alignment::Center)
        .style(move |_| components::surface(st.untagged_bg, st.border, theme::R_M))
        .into();
    let r: El<'a> = match st.bar {
        Some(bar_color) => Stack::with_children([r, left_pill(bar_color)]).into(),
        None => r,
    };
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
    focused_term: Option<&SessionKey>,
) -> El<'a> {
    let key = c.key();
    let hover = app.rail.drag.proj_hover.as_ref() == Some(&key);
    let quick_open = app.rail.quick_launch.as_ref() == Some(&key);
    let show_actions = hover || quick_open;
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
            folded_marks(groups, c, focused_term)
        },
        glyph(
            if pinned {
                components::ICON_STAR_ON
            } else {
                components::ICON_STAR
            },
            show_actions,
            Msg::Session(SessionMsg::PinProject(key.clone()))
        ),
        glyph(
            components::ICON_PLUS,
            show_actions,
            Msg::Session(SessionMsg::ToggleQuickLaunch(key.clone()))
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
    let mut out = column![
        container(space::horizontal())
            .height(theme::SP_XS)
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: drop.then_some(Background::Color(FG)),
                ..Default::default()
            }),
        head,
    ];
    if quick_open {
        let mut avail = app.new_session_node_agents(&key.node).0;
        if avail.is_empty() {
            avail.push(app.launch.agent.clone());
        }
        let mut clients = Row::new().spacing(SP1).align_y(Alignment::Center);
        for a in avail {
            let msg = Msg::Session(SessionMsg::NewAdhoc {
                project: key.clone(),
                agent: a.clone(),
            });
            clients = clients.push(components::agent_icon_btn(&a, msg));
        }
        let gear = iced::widget::tooltip(
            components::icon_btn_s(
                components::ICON_GEAR,
                Kind::Quiet,
                Msg::View(ViewMsg::OpenLaunch),
            ),
            components::boxed(
                container(t("Launch settings", T_META, FG)).padding([SP1, SP2]),
                theme::OVERLAY,
                theme::LINE_2,
                R_M,
            ),
            iced::widget::tooltip::Position::Bottom,
        )
        .gap(SP1)
        .snap_within_viewport(true);
        let strip = container(
            row![
                clients.wrap().vertical_spacing(SP1),
                space::horizontal(),
                gear,
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
        )
        .padding([SP1, SP2])
        .width(Length::Fill)
        .style(|_| components::surface(theme::OVERLAY, theme::LINE_2, R_M));
        out = out.push(container(strip).padding([0.0, SP1]));
    }
    out.into()
}

enum RailEntry<'a> {
    Session(&'a Assignment),
    Run(
        Option<&'a protoagent_core::pipeline::Run>,
        &'a str,
        Vec<&'a Assignment>,
    ),
}

fn rail_entries<'a>(
    app: &'a App,
    key: &ProjectKey,
    sessions: Vec<&'a Assignment>,
) -> Vec<RailEntry<'a>> {
    let runs: &[protoagent_core::pipeline::Run] =
        app.states.get(key).map_or(&[], |p| p.runs.as_slice());
    let run_map: std::collections::HashMap<&str, &protoagent_core::pipeline::Run> =
        runs.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut out = Vec::with_capacity(sessions.len());
    let mut group_idx: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for a in sessions {
        if a.run.is_empty() {
            out.push(RailEntry::Session(a));
            continue;
        }
        if let Some(&idx) = group_idx.get(a.run.as_str()) {
            if let Some(RailEntry::Run(_, _, steps)) = out.get_mut(idx) {
                steps.push(a);
            }
            continue;
        }
        let idx = out.len();
        group_idx.insert(a.run.as_str(), idx);
        let run = run_map.get(a.run.as_str()).copied();
        out.push(RailEntry::Run(run, &a.run, vec![a]));
    }
    out
}

fn run_group<'a>(
    p: Option<&'a ProjectState>,
    key: &ProjectKey,
    run: Option<&'a protoagent_core::pipeline::Run>,
    run_id: &'a str,
    step_count: usize,
    expanded: bool,
    step_rows: Vec<El<'a>>,
) -> El<'a> {
    let now = data::now_secs();
    let (st, title, meta) = match run {
        Some(run) => {
            let v = protoagent_ui_lib::pipeline_view::run_view(run, now);
            let st = super::project::run_state(v.state);
            let fallback = if run.branch.is_empty() {
                run.id.as_str()
            } else {
                run.branch.as_str()
            };
            let title = p.map_or(fallback, |ps| super::project::run_title(ps, run));
            let total = run.steps.len().max(1);
            let step_num = (run.cursor + 1).min(total);
            let cur_step = run
                .pipeline
                .steps
                .get(run.cursor)
                .map_or("", |s| s.id.as_str());
            let meta = if cur_step.is_empty() {
                format!("{} · {step_num}/{total}", run.pipeline.name)
            } else {
                format!("{cur_step} · {step_num}/{total}")
            };
            (st, title, meta)
        }
        None => {
            let meta = if step_count == 1 {
                "1 step".to_string()
            } else {
                format!("{step_count} steps")
            };
            (SessionState::Done, run_id, meta)
        }
    };
    let toggle = Msg::Session(SessionMsg::ToggleRun(key.clone(), run_id.to_string()));
    let open = match run {
        Some(_) => Msg::View(ViewMsg::OpenRun(key.clone(), run_id.to_string())),
        None => toggle.clone(),
    };
    let chevron = area(
        container(components::chevron(expanded))
            .center_x(12)
            .height(H_ROW_C)
            .align_y(Alignment::Center),
        false,
        toggle,
    );
    let main = area(
        row![
            state_mark(st),
            container(
                column![
                    fit(title, T_BODY, FG, SANS_SEMI),
                    fit(meta, T_META, FG_3, theme::SANS),
                ]
                .spacing(1),
            )
            .width(Length::Fill),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .padding(Padding::from([SP1, 0.0]))
        .width(Length::Fill),
        false,
        open,
    )
    .width(Length::Fill);
    let head = container(
        row![chevron, main]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding(Padding::from([0.0, SP2]));
    if !expanded {
        return head.into();
    }
    let mut col = Column::new().spacing(ROW_GAP).push(head);
    for sr in step_rows {
        col = col.push(container(sr).padding(Padding::ZERO.left(SP4)));
    }
    col.into()
}

/// Space between rail rows: a tinted row never touches its neighbour.
const ROW_GAP: f32 = 4.0;
/// Left presence pill inside a highlighted rail row (focused or shown in another pane).
const BAR_W: f32 = 3.0;
const BAR_INSET_X: f32 = 3.0;
const BAR_INSET_Y: f32 = theme::SP_S;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowPresence {
    Idle,
    Shown,
    Focused,
}

#[derive(Debug, Clone, Copy)]
struct RailRowStyle {
    bar: Option<Color>,
    border: Color,
    untagged_bg: Color,
    title_bold: bool,
}

fn row_presence(
    session: &SessionKey,
    active: Option<&SessionKey>,
    dragging: Option<&SessionKey>,
    shown: &std::collections::HashSet<&SessionKey>,
) -> RowPresence {
    if active == Some(session) || dragging == Some(session) {
        RowPresence::Focused
    } else if shown.contains(session) {
        RowPresence::Shown
    } else {
        RowPresence::Idle
    }
}

fn row_style(p: RowPresence) -> RailRowStyle {
    match p {
        RowPresence::Focused => RailRowStyle {
            bar: Some(FG),
            border: FG_3,
            untagged_bg: theme::OVERLAY,
            title_bold: true,
        },
        RowPresence::Shown => RailRowStyle {
            bar: Some(FG_3),
            border: theme::DECOR,
            untagged_bg: theme::RAISED,
            title_bold: false,
        },
        RowPresence::Idle => RailRowStyle {
            bar: None,
            border: Color::TRANSPARENT,
            untagged_bg: Color::TRANSPARENT,
            title_bold: false,
        },
    }
}

fn left_pill<'a>(color: Color) -> El<'a> {
    container(
        container(space::vertical())
            .width(BAR_W)
            .height(Length::Fill)
            .style(move |_| components::surface(color, color, theme::R_PILL)),
    )
    .height(Length::Fill)
    .padding(Padding {
        top: BAR_INSET_Y,
        bottom: BAR_INSET_Y,
        left: BAR_INSET_X,
        right: 0.0,
    })
    .into()
}

/// Compact session row; a press-drag reorders, a click opens its terminal.
fn rail_row<'a>(
    app: &'a App,
    c: &'a HomeCard,
    a: &'a Assignment,
    n: usize,
    presence: RowPresence,
    groups: &OpenGroups<'_>,
    focused_term: Option<&SessionKey>,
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
    let st = row_style(presence);
    let (project, session) = (key.clone(), key.session(&a.id));
    let row = components::compact_session_row(
        &v,
        RowCtx {
            // the selection is drawn below, on top of a colour tag
            on: false,
            num: (n < 10).then_some(n),
            show_num: app.keys.digit_mods_held,
            // an open session shows its group's number at the right, inside the hover tint
            end: open_mark(groups, &session, focused_term),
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
        st.title_bold,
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
            super::project::row_menu(app, p, a, &a.effective_status(&p.daemon_status), true)
        });
    // a colour tag keeps its tint; the presence pill and border read above any tint
    let tint = app.tab_color(&session).and_then(theme::tag_tint);
    let bg = tint.unwrap_or(st.untagged_bg);
    let row: El<'a> = container(row)
        .style(move |_| components::surface(bg, st.border, theme::R_M))
        .into();
    let mut layers: Vec<El<'a>> = vec![row];
    if let Some(bar_color) = st.bar {
        layers.push(left_pill(bar_color));
    }
    layers.push(drag.into());
    crate::w::popover(
        Stack::with_children(layers),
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

/// An open session's group number: filled when focused, lifted while its tab is shown.
fn open_mark<'a>(
    groups: &OpenGroups<'_>,
    session: &SessionKey,
    focused_term: Option<&SessionKey>,
) -> Option<El<'a>> {
    let &(n, shown) = groups.get(session)?;
    let focused = shown && focused_term == Some(session);
    Some(group_mark(n, shown, focused))
}

/// Where a session is open: its group's number (`Workspace::all_panes` order, from 1) and
/// whether its tab is the one shown there.
#[cfg(test)]
fn open_group(app: &App, session: &SessionKey) -> Option<(usize, bool)> {
    open_groups(&app.ws).get(session).copied()
}

/// The marks of a folded project's open sessions: one per group, reflecting shown/focused state.
fn folded_marks<'a>(
    groups: &OpenGroups<'_>,
    c: &HomeCard,
    focused_term: Option<&SessionKey>,
) -> El<'a> {
    if groups.is_empty() {
        return row![].into();
    }
    let mut found = std::collections::BTreeMap::<usize, (bool, bool)>::new();
    for a in &c.assignments {
        let sk = c.key().session(&a.id);
        if let Some(&(n, shown)) = groups.get(&sk) {
            let entry = found.entry(n).or_default();
            entry.0 |= shown;
            entry.1 |= shown && focused_term == Some(&sk);
        }
    }
    // each mark carries its own right gap
    row(found
        .into_iter()
        .map(|(n, (shown, focused))| group_mark(n, shown, focused)))
    .into()
}

/// A group number in a box (`open_mark`): filled when focused, lifted while shown, muted otherwise.
fn group_mark<'a>(n: usize, shown: bool, focused: bool) -> El<'a> {
    let (bg, fg, line, bold) = match (focused, shown) {
        (true, true) => (FG, theme::CANVAS, FG, true),
        (false, true) => (theme::OVERLAY, FG, theme::FG_3, false),
        (_, false) => (Color::TRANSPARENT, FG_3, theme::LINE_2, false),
    };
    let label = if bold {
        semi(n.to_string(), T_META, fg)
    } else {
        t(n.to_string(), T_META, fg)
    };
    container(
        container(label)
            .center_x(18)
            .center_y(18)
            .style(move |_| components::surface(bg, line, theme::R_S)),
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

    #[test]
    fn row_presence_distinguishes_focused_shown_and_hidden() {
        let mut app = App::default();
        let p = ProjectKey::local("/p");
        let (a, hidden, b, aux) = (
            SessionKey::local("a"),
            SessionKey::local("hidden"),
            SessionKey::local("b"),
            SessionKey::local("aux"),
        );
        app.ws.open(&p, &hidden, None);
        app.ws.open(&p, &a, None);
        app.ws
            .open(&p, &b, Some(iced::widget::pane_grid::Axis::Vertical));
        app.screen = Screen::Terminal;

        let shown: std::collections::HashSet<&SessionKey> = app.shown_sessions().collect();
        let active = app.ws.focused_key();
        assert_eq!(row_presence(&b, active, None, &shown), RowPresence::Focused);
        assert_eq!(row_presence(&a, active, None, &shown), RowPresence::Shown);
        assert_eq!(
            row_presence(&hidden, active, None, &shown),
            RowPresence::Idle
        );

        // An auxiliary OS window stays Shown while main is on Screen::Project.
        let os_win = crate::workspace::Win::Os(iced::window::Id::unique());
        app.ws
            .adopt(os_win, crate::workspace::Group::new(aux.clone()));
        app.screen = Screen::Project(p.clone());
        app.selected = Some((p, a.clone()));

        let shown: std::collections::HashSet<&SessionKey> = app.shown_sessions().collect();
        let active = app.selected.as_ref().map(|(_, s)| s);
        assert_eq!(row_presence(&a, active, None, &shown), RowPresence::Focused);
        assert_eq!(row_presence(&aux, active, None, &shown), RowPresence::Shown);
        assert_eq!(row_presence(&b, active, None, &shown), RowPresence::Idle);
    }

    #[test]
    fn rail_entries_groups_runs_with_and_without_loaded_metadata() {
        let mut app = App::default();
        let p = ProjectKey::local("/p");
        let a_standalone = Assignment {
            id: "s1".into(),
            ..Default::default()
        };
        let a_loaded_1 = Assignment {
            id: "l1".into(),
            run: "run-loaded".into(),
            ..Default::default()
        };
        let a_loaded_2 = Assignment {
            id: "l2".into(),
            run: "run-loaded".into(),
            ..Default::default()
        };
        let a_unloaded_1 = Assignment {
            id: "u1".into(),
            run: "run-unloaded".into(),
            ..Default::default()
        };
        let a_unloaded_2 = Assignment {
            id: "u2".into(),
            run: "run-unloaded".into(),
            ..Default::default()
        };
        let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-step-gate.json"
        ))
        .expect("run-step-gate fixture parses");
        run.id = "run-loaded".into();
        let st = ProjectState {
            node: NodeId::local(),
            path: "/p".into(),
            runs: vec![run],
            ..Default::default()
        };
        app.states.insert(p.clone(), st);

        let sessions = vec![
            &a_standalone,
            &a_loaded_1,
            &a_unloaded_1,
            &a_loaded_2,
            &a_unloaded_2,
        ];
        let entries = rail_entries(&app, &p, sessions);
        assert_eq!(entries.len(), 3);
        assert!(matches!(entries[0], RailEntry::Session(a) if a.id == "s1"));
        assert!(matches!(
            &entries[1],
            RailEntry::Run(Some(r), id, steps)
                if r.id == "run-loaded"
                    && *id == "run-loaded"
                    && steps.iter().map(|a| a.id.as_str()).collect::<Vec<_>>() == ["l1", "l2"]
        ));
        assert!(matches!(
            &entries[2],
            RailEntry::Run(None, id, steps)
                if *id == "run-unloaded"
                    && steps.iter().map(|a| a.id.as_str()).collect::<Vec<_>>() == ["u1", "u2"]
        ));
    }

    #[test]
    fn feed_need_reason_clears_after_turn_end_and_matches_error_kind() {
        use protoagent_core::feed::Item;
        use protoagent_protocol::events::TurnErrorKind;
        use protoagent_ui_lib::model::NeedReason;

        // Real LoopAborted TurnEnd without "loop" substring in `error`.
        let aborted = [Item::TurnEnd {
            cost_usd: 0.1,
            error: Some("repeated identical failing calls".into()),
            error_kind: Some(TurnErrorKind::LoopAborted),
        }];
        assert_eq!(feed_need_reason(&aborted), Some(NeedReason::LoopAborted));

        let budget = [Item::TurnEnd {
            cost_usd: 5.0,
            error: Some("spend cap hit".into()),
            error_kind: Some(TurnErrorKind::BudgetExceeded),
        }];
        assert_eq!(feed_need_reason(&budget), Some(NeedReason::BudgetExceeded));

        // Answered elicitation / auth / old loop abort superseded by successful turn -> None.
        let resolved = [
            Item::Elicitation {
                request_id: "e1".into(),
                message: "Name?".into(),
                schema: serde_json::Value::Null,
                resolved: false,
            },
            Item::User {
                text: "Alice".into(),
                uuid: String::new(),
                attachments: vec![],
            },
            Item::TurnEnd {
                cost_usd: 0.2,
                error: None,
                error_kind: None,
            },
        ];
        assert_eq!(feed_need_reason(&resolved), None);

        // Explicitly resolved elicitation & auth clear immediately without a new Item::User.
        let resolved_in_place = [
            Item::Elicitation {
                request_id: "e2".into(),
                message: "Region?".into(),
                schema: serde_json::Value::Null,
                resolved: true,
            },
            Item::AuthRequired {
                message: "Login".into(),
                auth_methods: vec![],
                terminal_cmd: None,
                resolved: true,
            },
        ];
        assert_eq!(feed_need_reason(&resolved_in_place), None);

        // LoopAborted followed by a cancel-ack normal TurnEnd in the SAME turn stays visible.
        let abort_then_cancel_ack = [
            Item::TurnEnd {
                cost_usd: 0.1,
                error: Some("repeated failures".into()),
                error_kind: Some(TurnErrorKind::LoopAborted),
            },
            Item::TurnEnd {
                cost_usd: 0.1,
                error: None,
                error_kind: None,
            },
        ];
        assert_eq!(
            feed_need_reason(&abort_then_cancel_ack),
            Some(NeedReason::LoopAborted)
        );

        // Once the user sends a new prompt, the prior turn's abort clears.
        let old_abort_then_new_turn = [
            Item::TurnEnd {
                cost_usd: 0.1,
                error: Some("repeated failures".into()),
                error_kind: Some(TurnErrorKind::LoopAborted),
            },
            Item::User {
                text: "try another approach".into(),
                uuid: String::new(),
                attachments: vec![],
            },
            Item::TurnEnd {
                cost_usd: 0.2,
                error: None,
                error_kind: None,
            },
        ];
        assert_eq!(feed_need_reason(&old_abort_then_new_turn), None);

        // An unanswered elicitation stays active even if later text arrives in the same turn.
        let elicitation_then_text = [
            Item::Elicitation {
                request_id: "e1".into(),
                message: "Region?".into(),
                schema: serde_json::Value::Null,
                resolved: false,
            },
            Item::Text {
                text: "waiting for your answer".into(),
                scope_id: None,
            },
        ];
        assert_eq!(
            feed_need_reason(&elicitation_then_text),
            Some(NeedReason::ElicitationRequest)
        );
    }
}
