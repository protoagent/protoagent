//! The run screen and the project's Pipelines tab (docs/ui/mockup/pipeline.html).

use super::project::{run_row_opt, run_state, run_title};
use super::*;
use crate::app::RunMsg;
use crate::data::SessionState;
use crate::persist::AgentKind;
use components::{boxed, btn, id, label, semi, state_block, t, Block, Kind};
use iced::widget::{column, pick_list, text_input};
use protoagent_core::pipeline::verdict::MergedFinding;
use protoagent_core::pipeline::{JoinPolicy, Pipeline, Run, RunState, StepKind};
use protoagent_protocol::RunVerb;
use protoagent_ui_lib::pipeline_studio::{
    self as ps, FindingsFilter, PipelinePreset, StepDraft, StepPill,
};
use protoagent_ui_lib::pipeline_view::{self as pv, Panel};
use theme::{
    FG, FG_2, FG_3, RAISED, R_L, SP1, SP2, SP3, SP4, SP5, SP_S, T_BODY, T_META, T_PAGE, T_TITLE,
};

/// Width of the history column beside the panel (`.now` of the mockup).
const SIDE_W: f32 = 360.0;
/// Width of the pipelines sidebar.
const LIST_W: f32 = 250.0;
/// Width of a field's name in the Step Inspector.
const FIELD_W: f32 = 60.0;

fn act(p: &ProjectState, r: &Run, verb: RunVerb) -> Msg {
    Msg::Run(RunMsg::Action {
        project: p.key(),
        run: r.id.clone(),
        verb,
        reason: String::new(),
    })
}

fn terminal(p: &ProjectState, session: &str) -> Msg {
    Msg::Session(SessionMsg::OpenTerminal {
        project: p.key(),
        session: p.key().session(session),
    })
}

/// Mono lines on the terminal background: a step session's last lines.
fn term<'a>(lines: &[(String, bool)]) -> El<'a> {
    let c = column(
        lines
            .iter()
            .map(|(s, bold)| t(s.clone(), T_META, if *bold { FG } else { FG_2 }).font(theme::MONO))
            .map(El::from),
    );
    boxed(c, theme::TERM_BG, theme::TERM_BG, R_L)
        .padding(SP3)
        .width(Length::Fill)
        .clip(true)
        .into()
}

pub(super) fn run_screen<'a>(app: &'a App, p: &'a ProjectState, run: &str) -> El<'a> {
    let back = Msg::Nav(NavMsg::OpenProject(p.key()));
    let Some(r) = p.runs.iter().find(|r| r.id == run) else {
        return state_block(Block::Empty {
            title: "Run not found".into(),
            why: "It was deleted, or the project has not loaded it yet.".into(),
            action: Some(("Back to project", back)),
        });
    };
    let now = data::now_secs();
    let v = pv::run_view(r, now);
    let crumb = row![
        components::area(
            t("Pipelines", T_META, FG_3),
            false,
            Msg::Run(RunMsg::Back {
                project: p.key(),
                pipeline: r.pipeline.name.clone(),
            })
        ),
        t("/", T_META, FG_3),
        id(r.pipeline.name.clone(), FG_3),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    let st = run_state(v.state);
    let mut meta = row![
        row![
            components::state_mark(st),
            components::state_word_as(st, v.state)
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center),
        t(v.time.clone(), T_META, FG_2),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    if let Some(cost) = &v.cost {
        meta = meta.push(t(cost.clone(), T_META, FG_2));
    }
    if !v.branch.is_empty() {
        meta = meta.push(id(v.branch.clone(), FG_2));
    }
    if !r.tree.is_empty() {
        let base_s: String = r.base.chars().take(7).collect();
        let tree_s: String = r.tree.chars().take(7).collect();
        let label = if base_s.is_empty() {
            format!("tree {tree_s}")
        } else {
            format!("{base_s} -> {tree_s}")
        };
        meta = meta.push(id(label, FG_3));
    }
    meta = meta.push(id(format!("run {}", v.id), FG_3));
    // run-level actions only in the header: none once the run is over
    let mut acts = Row::new().spacing(SP2);
    if r.state == RunState::Running {
        acts = acts.push(btn(
            "Pause",
            Kind::Quiet,
            false,
            None,
            act(p, r, RunVerb::Pause),
        ));
    }
    if matches!(r.state, RunState::Running | RunState::Paused) {
        acts = acts.push(btn(
            "Abort",
            Kind::Quiet,
            false,
            None,
            act(p, r, RunVerb::Abort),
        ));
    }
    let is_over = matches!(
        r.state,
        RunState::Done | RunState::Aborted | RunState::Failed
    );
    if is_over {
        acts = acts.push(btn(
            "Delete run…",
            Kind::Danger,
            false,
            None,
            Msg::Run(RunMsg::DeleteOpen {
                project: p.key(),
                run: r.id.clone(),
            }),
        ));
    }
    let head = row![
        column![semi(run_title(p, r).to_string(), T_PAGE, FG), meta]
            .spacing(SP1)
            .width(Length::Fill),
        acts,
    ]
    .spacing(SP3);

    let nodes = pv::nodes(r, now);
    let graph = components::pipeline_graph(&nodes, &pv::arcs(r), app.runs.sel, |i| {
        // a second click on the picked node goes back to the run's own step
        Msg::Run(RunMsg::Pick((app.runs.sel != Some(i)).then_some(i)))
    });
    let now_row = row![
        container(panel(app, p, r, &nodes, app.runs.sel, false)).width(Length::Fill),
        container(history(p, r)).width(SIDE_W),
    ]
    .spacing(SP5);
    let mut col = column![crumb, head, components::scroll_x(graph)].spacing(SP4);
    if is_over {
        col = col.push(outcome_strip(p, r, &v));
    }
    if let Some(mf) = merged_findings_card(app, p, r) {
        col = col.push(mf);
    }
    components::scroll(col.push(now_row).padding(SP5).width(Length::Fill))
}

/// Pipeline Studio `3B`: Merged Findings panel with consensus/client filter chips and triage.
fn merged_findings_card<'a>(app: &'a App, p: &'a ProjectState, r: &'a Run) -> Option<El<'a>> {
    let merged = ps::merged_findings_for_run(r);
    if merged.is_empty() {
        return None;
    }
    let consensus_count = merged.iter().filter(|f| f.consensus).count();
    let mut clients: Vec<String> = Vec::new();
    for f in &merged {
        for src in &f.found_by {
            if !clients.iter().any(|c| c == &src.client) {
                clients.push(src.client.clone());
            }
        }
    }
    let mut filters = Row::new().spacing(SP1).align_y(Alignment::Center);
    filters = filters.push(components::chip(
        &format!("All ({})", merged.len()),
        None,
        app.runs.findings_filter == FindingsFilter::All,
        Msg::Run(RunMsg::SetFindingsFilter(FindingsFilter::All)),
    ));
    filters = filters.push(components::chip(
        &format!("Consensus ({consensus_count})"),
        None,
        app.runs.findings_filter == FindingsFilter::ConsensusOnly,
        Msg::Run(RunMsg::SetFindingsFilter(FindingsFilter::ConsensusOnly)),
    ));
    for c in clients {
        let active = app.runs.findings_filter == FindingsFilter::ByClient(c.clone());
        let cnt = merged
            .iter()
            .filter(|f| f.found_by.iter().any(|s| s.client == c))
            .count();
        filters = filters.push(components::chip(
            &format!("{c} ({cnt})"),
            None,
            active,
            Msg::Run(RunMsg::SetFindingsFilter(FindingsFilter::ByClient(c))),
        ));
    }
    let dismissed: std::collections::BTreeSet<usize> = app
        .runs
        .dismissed_findings
        .iter()
        .filter(|(rid, _)| rid == &r.id)
        .map(|(_, idx)| *idx)
        .collect();
    let visible = ps::filter_merged_findings(&merged, &app.runs.findings_filter, &dismissed);
    let fix = fix_button(app, p, r, &visible);
    // a run without a worktree works in the project's folder
    let base = if r.worktree.is_empty() {
        &p.path
    } else {
        &r.worktree
    };
    let mut rows = column![].spacing(SP1);
    if visible.is_empty() {
        rows = rows.push(t("No findings match the current filter.", T_META, FG_3));
    } else {
        for (idx, f) in visible {
            let (mark, badge) = if f.consensus {
                (Some(SessionState::Error), "consensus")
            } else {
                (None, "solo")
            };
            let mut badge_inner = Row::new().spacing(SP_S).align_y(Alignment::Center);
            if let Some(m) = mark {
                badge_inner = badge_inner.push(components::state_mark(m));
            }
            badge_inner = badge_inner.push(t(badge, T_META, if f.consensus { FG } else { FG_2 }));
            let mut line = Row::new().spacing(SP2).align_y(Alignment::Center);
            line = line.push(
                boxed(badge_inner, theme::OVERLAY, iced::Color::TRANSPARENT, R_L)
                    .padding([SP1, SP2]),
            );
            for src in &f.found_by {
                let tag = if src.model.is_empty() {
                    src.client.clone()
                } else {
                    format!("{} · {}", src.client, src.model)
                };
                line = line.push(
                    boxed(
                        t(tag, T_META, FG_2),
                        theme::OVERLAY,
                        iced::Color::TRANSPARENT,
                        R_L,
                    )
                    .padding([SP1, SP2]),
                );
            }
            if let Some(file) = &f.canonical.file {
                let at = match f.canonical.line {
                    Some(l) => format!("{file}:{l}"),
                    None => file.clone(),
                };
                line = line.push(components::link(
                    &at,
                    Msg::Files(crate::FilesMsg::Editor(crate::app::EditorMsg::OpenOn {
                        node: p.node.clone(),
                        path: ps::finding_path(base, file),
                        line: f.canonical.line.map(|l| l.saturating_sub(1) as usize),
                    })),
                ));
            }
            let text = f.canonical.message.clone();
            line = line
                .push(container(t(text, T_META, FG).font(theme::MONO)).width(Length::Fill))
                .push(btn(
                    "Dismiss",
                    Kind::Quiet,
                    false,
                    None,
                    Msg::Run(RunMsg::ToggleDismissFinding(r.id.clone(), idx)),
                ));
            rows = rows.push(line);
        }
    }
    Some(
        boxed(
            column![
                row![
                    semi("Merged findings", T_TITLE, FG),
                    container(filters).width(Length::Fill),
                    fix,
                ]
                .spacing(SP3)
                .align_y(Alignment::Center),
                rows,
            ]
            .spacing(SP2),
            RAISED,
            theme::LINE_2,
            R_L,
        )
        .padding(SP3)
        .width(Length::Fill)
        .into(),
    )
}

/// "Fix selected": the shown findings go as feedback to the step that fixes them, and the run
/// replays from it. Disabled, with the reason, while the run cannot replay.
fn fix_button<'a>(
    app: &App,
    p: &ProjectState,
    r: &Run,
    visible: &[(usize, &MergedFinding)],
) -> El<'a> {
    let Some(step) = ps::fix_target(r, app.runs.sel) else {
        return column![].into();
    };
    let send = Msg::Run(RunMsg::Replay {
        project: p.key(),
        run: r.id.clone(),
        step,
        feedback: ps::fix_feedback(visible),
    });
    let can = r.replay_start(step);
    let ready = can.is_ok() && !visible.is_empty();
    let button = btn(
        &format!("Fix selected ({})", visible.len()),
        Kind::Normal,
        false,
        None,
        send.clone(),
    )
    .on_press_maybe(ready.then_some(send));
    let hint = match can {
        Ok(_) => format!("replays from {}", r.pipeline.steps[step].id),
        Err(why) => why,
    };
    row![t(hint, T_META, FG_3), button]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into()
}

/// `.ph3`: mark, title, state word, the facts after it.
fn ph3<'a>(
    mark: Option<SessionState>,
    title: String,
    word: Option<SessionState>,
    rest: String,
) -> El<'a> {
    let mut r = Row::new().spacing(SP2).align_y(Alignment::Center);
    if let Some(m) = mark {
        r = r.push(components::state_mark(m));
    }
    r = r.push(semi(title, T_TITLE, FG));
    if let Some(w) = word {
        r = r.push(components::state_word(w));
    }
    r.push(t(rest, T_META, FG_3)).into()
}

/// What the step the panel is about needs: one primary action (pipeline_view::primary).
/// `sel`: the step the user picked; None — the run's own step. `card`: the queue's card, where
/// Enter opens the run, so no button wears it.
pub(super) fn panel<'a>(
    app: &'a App,
    p: &'a ProjectState,
    r: &'a Run,
    nodes: &[pv::NodeView],
    sel: Option<usize>,
    card: bool,
) -> El<'a> {
    let (i, kind) = pv::panel(r, sel);
    let enter = (!card).then_some("Enter");
    let Some(n) = nodes.get(i) else {
        return column![].into();
    };
    let session = pv::step_session(r, i);
    let tail: &[(String, bool)] = match session {
        Some(s) if app.runs.tail.0 == s => &app.runs.tail.1,
        _ => &[],
    };
    let attempt = match n.attempt {
        Some((a, max)) if max > 0 => format!(" · attempt {a} of {max}"),
        Some((a, _)) => format!(" · attempt {a}"),
        None => String::new(),
    };
    let mut c = Column::new().spacing(SP3);
    match kind {
        Panel::Running | Panel::Step => {
            let (mark, word) = match n.look {
                pv::Look::Current(s) => (Some(s), Some(s)),
                pv::Look::Done => (Some(SessionState::Done), None),
                pv::Look::Pending => (None, None),
            };
            c = c.push(ph3(
                mark,
                n.id.clone(),
                word,
                format!("{}{attempt}", n.line2),
            ));
            let what = match pv::spend_text(&r.steps[i].spend) {
                Some(spend) => format!("{} · {spend}", n.line3),
                None => n.line3.clone(),
            };
            c = c.push(t(what, T_BODY, FG_2));
            let mut acts = Row::new().spacing(SP2);
            if let Some(s) = session {
                acts = acts.push(btn(
                    "Open terminal",
                    Kind::Primary,
                    false,
                    enter,
                    terminal(p, s),
                ));
            }
            // the join needs every member of a `parallel` group: it replays from the first
            if let Some(from) = sel.and_then(|_| r.replay_start(i).ok()) {
                let name = if from == i {
                    "Replay from here".to_string()
                } else {
                    format!("Replay from {}", r.pipeline.steps[from].id)
                };
                acts = acts.push(btn(
                    &name,
                    Kind::Normal,
                    false,
                    None,
                    Msg::Run(RunMsg::Replay {
                        project: p.key(),
                        run: r.id.clone(),
                        step: from,
                        feedback: String::new(),
                    }),
                ));
            }
            if sel.is_some() {
                acts = acts.push(btn(
                    "Back to the current step",
                    Kind::Quiet,
                    false,
                    None,
                    Msg::Run(RunMsg::Pick(None)),
                ));
            }
            c = c.push(acts);
            if !tail.is_empty() {
                c = c.push(term(tail));
            }
        }
        Panel::Gate => {
            c = c.push(ph3(
                Some(SessionState::Waiting),
                n.line3.clone(),
                Some(SessionState::Waiting),
                n.line2.trim_start_matches("since ").to_string(),
            ));
            let mut acts = row![
                btn(
                    "Approve",
                    Kind::Primary,
                    false,
                    enter,
                    act(p, r, RunVerb::Approve)
                ),
                btn(
                    "Reject…",
                    Kind::Normal,
                    false,
                    None,
                    Msg::Run(RunMsg::RejectOpen {
                        project: p.key(),
                        run: r.id.clone(),
                    })
                ),
            ]
            .spacing(SP2);
            let file = pv::gate_handoff(r, i);
            // the step whose handoff the gate asks about
            let from = file
                .as_deref()
                .and_then(|f| f.strip_prefix("handoff-")?.strip_suffix(".md"));
            let from_i = from.and_then(|f| r.pipeline.steps.iter().position(|s| s.id == f));
            if let (Some(f), Some(s)) = (from, from_i.and_then(|j| pv::step_session(r, j))) {
                acts = acts.push(btn(
                    &format!("Open {f} terminal"),
                    Kind::Quiet,
                    false,
                    None,
                    terminal(p, s),
                ));
            }
            c = c.push(acts);
            if let Some(file) = file.clone() {
                let text = p.run_files.get(&r.id).map_or("", |f| f.handoff.as_str());
                let body: El = if text.is_empty() {
                    t(
                        if p.key().node.is_local() {
                            "The step wrote no handoff."
                        } else {
                            "The handoff is on the node; open the step's terminal to read it."
                        },
                        T_BODY,
                        FG_3,
                    )
                    .into()
                } else {
                    t(text.to_string(), T_META, FG_2)
                        .font(theme::MONO)
                        .wrapping(iced::widget::text::Wrapping::Word)
                        .into()
                };
                let fname = row![
                    id(file, FG_3),
                    space::horizontal(),
                    t(format!("from {}", from.unwrap_or_default()), T_META, FG_3)
                ]
                .align_y(Alignment::Center);
                c = c.push(
                    boxed(column![fname, body].spacing(SP2), RAISED, RAISED, R_L)
                        .padding([SP3, SP4])
                        .width(Length::Fill),
                );
            }
        }
        Panel::Failed => {
            let mut actions = vec![
                ("Retry", act(p, r, RunVerb::Retry)),
                ("Skip", act(p, r, RunVerb::Skip)),
            ];
            if let Some(s) = session {
                actions.push(("Open terminal", terminal(p, s)));
            }
            c = c.push(state_block(Block::Failed {
                title: format!("{} failed — run paused", n.id),
                why: format!(
                    "{}{attempt}. Retry runs {} once more; Skip goes on to the next step.",
                    n.line2, n.id
                ),
                lines: tail.to_vec(),
                actions,
            }));
        }
        Panel::Paused => {
            c = c.push(ph3(
                Some(SessionState::Error),
                "Run paused".into(),
                None,
                format!("at {}", n.id),
            ));
            c = c.push(t(
                "Nothing runs until you resume; the time limit does not count while paused.",
                T_BODY,
                FG_2,
            ));
            c = c.push(btn(
                "Resume",
                Kind::Primary,
                false,
                enter,
                act(p, r, RunVerb::Resume),
            ));
        }
        Panel::Over => {
            c = c.push(summary_tabs(app, p, r));
        }
    }
    c.into()
}

/// `.hist`: what happened, oldest first: time, step (`run` for the run itself), event. A
/// headless step's last handoff or failure also says what its `claude -p` reported.
fn history<'a>(p: &ProjectState, r: &Run) -> El<'a> {
    let reported = |step: &str| {
        let i = r.pipeline.steps.iter().position(|s| s.id == step)?;
        p.step_results.get(r.steps[i].state.assignment()?)
    };
    let last_end = |step: &str| {
        (r.history.iter())
            .rposition(|h| h.step == step && matches!(h.event.as_str(), "handoff" | "failed"))
    };
    let rows = r.history.iter().enumerate().map(|(n, h)| -> El<'a> {
        let mut what = if h.detail.is_empty() {
            h.event.clone()
        } else {
            format!("{} · {}", h.event, h.detail)
        };
        if let Some(res) = reported(&h.step).filter(|_| last_end(&h.step) == Some(n)) {
            what = format!("{what} · {}", step_result_text(res));
        }
        let step: El = if h.step.is_empty() {
            t("run", T_META, FG_2).into()
        } else {
            id(h.step.clone(), FG_2).into()
        };
        row![
            container(t(data::clock(&h.at), T_META, FG_3)).width(44),
            container(step).width(104),
            components::fit(what, T_META, FG, theme::SANS),
        ]
        .spacing(SP2)
        .padding([SP1, 0.0])
        .into()
    });
    column![label("History"), column(rows)].spacing(SP2).into()
}

/// `$0.0054 · 7 turns · 1 denied`
fn step_result_text(r: &protoagent_core::pipeline::StepResult) -> String {
    let mut parts = vec![format!("${:.4}", r.cost_usd), format!("{} turns", r.turns)];
    if r.denials > 0 {
        parts.push(format!("{} denied", r.denials));
    }
    if r.is_error {
        parts.push(r.subtype.clone());
    }
    parts.join(" · ")
}

// ═══ Pipelines tab ═══

/// The project's Pipelines tab: the list with its search on the left, and beside it the picked
/// pipeline (its graph, runs and commands) or the Create panel.
pub(super) fn pipelines<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let sel = app.runs.shown(p);
    let detail: El = if app.runs.creating {
        create_pipeline_panel(app, p)
    } else {
        match sel.and_then(|s| p.pipelines.iter().find(|(n, _)| n == s)) {
            None => state_block(Block::Empty {
                title: "No pipelines yet".into(),
                why: "A pipeline is a TOML file in .protoagent/pipelines/: agent steps, commands and gates that run one after another.".into(),
                action: Some(("New pipeline", Msg::Run(RunMsg::OpenCreate))),
            }),
            Some((name, Ok(spec))) => pipeline(app, p, name, spec),
            Some((name, Err(e))) => state_block(Block::Failed {
                title: format!("{name}.toml is not a valid pipeline"),
                why: "Fix the file; the list reads it again on the next refresh.".into(),
                lines: e.lines().map(|l| (l.to_string(), false)).collect(),
                actions: vec![(
                    "Edit TOML",
                    Msg::Window(WindowMsg::OpenUrl(crate::app::toml_path(&p.path, name))),
                )],
            }),
        }
    };
    row![
        container(pipelines_list(app, p, sel.filter(|_| !app.runs.creating))).width(LIST_W),
        // the scrollbar gets its own band beside the cards
        components::scroll(container(detail).padding(Padding::ZERO.right(SP3))),
    ]
    .spacing(SP4)
    .height(Length::Fill)
    .into()
}

/// The sidebar of the Pipelines tab: New and the search stay, the rows scroll.
fn pipelines_list<'a>(app: &'a App, p: &'a ProjectState, sel: Option<&str>) -> El<'a> {
    let head = row![
        label("Pipelines"),
        space::horizontal(),
        btn(
            "+ New",
            Kind::Quiet,
            true,
            None,
            Msg::Run(RunMsg::OpenCreate)
        ),
    ]
    .align_y(Alignment::Center);
    let search = text_input("Search pipelines", &app.runs.filter)
        .on_input(|x| Msg::Run(RunMsg::Filter(x)))
        .size(T_BODY)
        .padding([SP1, SP3])
        .width(Length::Fill)
        .style(|_, s| components::input_style(s));
    let shown = ps::matching(
        &app.runs.filter,
        p.pipelines.iter().map(|(n, _)| n.as_str()),
    );
    let mut rows = column![].spacing(SP1);
    if shown.is_empty() && !p.pipelines.is_empty() {
        rows = rows.push(t("No pipelines match.", T_META, FG_3));
    }
    for i in shown {
        let (name, spec) = &p.pipelines[i];
        let on = sel == Some(name);
        let (sub, mark) = match spec {
            Err(_) => ("invalid TOML".to_string(), Some(SessionState::Error)),
            Ok(s) => (
                components::count(s.steps.len(), "step", "steps"),
                // newest first
                (p.runs.iter().find(|r| &r.pipeline.name == name))
                    .map(|r| run_state(pv::run_view(r, data::now_secs()).state)),
            ),
        };
        rows = rows.push(components::side_row(
            components::fit(
                name.clone(),
                T_BODY,
                if on { FG } else { FG_2 },
                theme::SANS,
            ),
            t(sub, T_META, FG_3).into(),
            mark.map_or_else(
                || space::horizontal().width(0).into(),
                components::state_mark,
            ),
            on,
            Msg::Run(RunMsg::Select(name.clone())),
        ));
    }
    column![head, search, components::scroll(rows)]
        .spacing(SP2)
        .into()
}

/// Pipeline Studio `1B`: preset creator with live graph preview.
fn create_pipeline_panel<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let name_in = text_input("pipeline-name", &app.runs.new_name)
        .on_input(|s| Msg::Run(RunMsg::SetNewName(s)))
        .size(T_BODY)
        .padding([SP1, SP3])
        .width(240)
        .style(|_, s| components::input_style(s));
    let presets = Row::with_children(PipelinePreset::ALL.into_iter().map(|preset| {
        components::chip(
            preset.label(),
            None,
            app.runs.new_preset == preset,
            Msg::Run(RunMsg::PickPreset(preset)),
        )
    }))
    .spacing(SP1);
    let preview_name = if app.runs.new_name.trim().is_empty() {
        "pipeline"
    } else {
        app.runs.new_name.trim()
    };
    let preview_toml = app.runs.new_preset.to_toml(preview_name);
    let preview_el: El<'a> = match protoagent_core::pipeline::parse(&preview_toml, &p.roles) {
        Ok(spec) => components::scroll_x(components::pipeline_graph(
            &pv::preview_nodes(&spec, &p.roles),
            &pv::preview_arcs(&spec),
            None,
            |_| Msg::Noop,
        )),
        Err(e) => t(format!("{e}"), T_META, FG_2).into(),
    };
    let create_msg = Msg::Run(RunMsg::CreatePipeline { project: p.key() });
    let actions = row![
        btn(
            "Cancel",
            Kind::Quiet,
            false,
            None,
            Msg::Run(RunMsg::CloseCreate)
        ),
        btn("Create", Kind::Normal, false, None, create_msg),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    boxed(
        column![
            row![
                semi("New pipeline", T_TITLE, FG),
                container(name_in).width(Length::Fill),
                actions,
            ]
            .spacing(SP3)
            .align_y(Alignment::Center),
            row![
                presets,
                t(app.runs.new_preset.description().to_string(), T_META, FG_3),
            ]
            .spacing(SP3)
            .align_y(Alignment::Center),
            preview_el,
        ]
        .spacing(SP3),
        RAISED,
        theme::LINE_2,
        R_L,
    )
    .padding(SP4)
    .width(Length::Fill)
    .into()
}

/// A field of the Step Inspector: its name, the control and what follows it.
fn field<'a>(name: &'a str, control: impl Into<El<'a>>) -> El<'a> {
    row![
        container(t(name, T_META, FG_3)).width(FIELD_W),
        container(control).width(Length::Fill),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)
    .into()
}

/// A text field of the Step Inspector.
fn draft_input<'a>(
    hint: &'a str,
    value: &str,
    draft: &StepDraft,
    set: fn(&mut StepDraft, String),
) -> El<'a> {
    let draft = draft.clone();
    text_input(hint, value)
        .on_input(move |x| {
            let mut d = draft.clone();
            set(&mut d, x);
            Msg::Run(RunMsg::EditStep(d))
        })
        .size(T_BODY)
        .padding([SP1, SP3])
        .width(Length::Fill)
        .style(|_, s| components::input_style(s))
        .into()
}

/// A segmented choice of the Step Inspector: (label, value) per option.
fn draft_seg<'a, T: PartialEq + Copy>(
    options: &[(&str, T)],
    cur: T,
    draft: &StepDraft,
    set: fn(&mut StepDraft, T),
) -> El<'a> {
    let items = options.iter().map(|&(label, v)| {
        let mut d = draft.clone();
        set(&mut d, v);
        (label.to_string(), v == cur, Msg::Run(RunMsg::EditStep(d)))
    });
    components::seg(items.collect())
}

/// A picker of the Step Inspector.
fn draft_pick<'a>(
    options: Vec<String>,
    cur: String,
    draft: &StepDraft,
    set: fn(&mut StepDraft, String),
) -> El<'a> {
    let draft = draft.clone();
    pick_list(options, Some(cur), move |x| {
        let mut d = draft.clone();
        set(&mut d, x);
        Msg::Run(RunMsg::EditStep(d))
    })
    .text_size(T_BODY)
    .padding([SP_S, SP3])
    .width(Length::Fill)
    .style(|_, s| components::picker_style(s))
    .into()
}

/// The `on_fail` choice that clears it; not a valid step id.
const NO_STEP: &str = "(none)";

/// Pipeline Studio `2B`: Step Inspector card for the selected preview node. Its fields are a
/// draft until Save writes the changed ones into the TOML.
fn preview_inspector<'a>(
    app: &'a App,
    p: &'a ProjectState,
    name: &str,
    spec: &Pipeline,
    idx: usize,
) -> Option<El<'a>> {
    let step = spec.steps.get(idx)?;
    let edit = (app.runs.edit.as_ref()).filter(|e| e.of(&p.key(), name) && e.base.id == step.id)?;
    let d = &edit.draft;
    let mut pill_row = Row::new().spacing(SP1).align_y(Alignment::Center);
    for pill in ps::step_pills(step, &p.roles, &crate::app::known_profiles(p)) {
        let (mark, lbl) = match pill {
            // the fields below show these
            StepPill::Client(_) | StepPill::Model(_) => continue,
            StepPill::Role(r) => (None, format!("role: {r}")),
            StepPill::Skill(s) => (Some(SessionState::Running), s),
            StepPill::Broken(b) => (Some(SessionState::Error), format!("missing {b}")),
        };
        let mut inner = Row::new().spacing(SP_S).align_y(Alignment::Center);
        if let Some(m) = mark {
            inner = inner.push(components::state_mark(m));
        }
        inner = inner.push(t(lbl, T_META, FG));
        pill_row = pill_row
            .push(boxed(inner, theme::OVERLAY, iced::Color::TRANSPARENT, R_L).padding([SP1, SP2]));
    }
    if !step.requires.is_empty() {
        let needs = format!("requires: {}", step.requires.join(", "));
        pill_row = pill_row.push(t(needs, T_META, FG_3));
    }

    let mut left = column![].spacing(SP2).width(Length::Fill);
    let mut right = column![].spacing(SP2).width(Length::Fill);
    // who runs it: an agent step picks the client here, a role step has its role's
    let agent = match &step.kind {
        StepKind::Agent { .. } => Some(d.client.clone()),
        StepKind::Role { role } => (p.roles.iter())
            .find(|r| &r.id == role || &r.name == role)
            .map(|r| r.agent.clone()),
        StepKind::Run { .. } | StepKind::Gate { .. } => None,
    };
    if let Some(agent) = &agent {
        if matches!(step.kind, StepKind::Agent { .. }) {
            let mut names: Vec<String> = (p.profiles.iter())
                .filter(|x| x.pickable || x.name == d.client)
                .map(|x| x.name.clone())
                .collect();
            if !names.contains(&d.client) {
                names.push(d.client.clone());
            }
            left = left.push(field(
                "Client",
                draft_pick(names, d.client.clone(), d, |d, v| {
                    // another family does not know this one's models
                    if AgentKind::from_name(&v) != AgentKind::from_name(&d.client) {
                        d.model.clear();
                    }
                    d.client = v;
                }),
            ));
        }
        let kind = AgentKind::from_name(agent);
        let mut chips = Row::new().spacing(SP1);
        let known = app.launch.models_for(&p.node, kind);
        for (value, label) in crate::modal::model_chips(kind, known) {
            let on = d.model == value;
            let picked = StepDraft {
                model: value,
                ..d.clone()
            };
            chips = chips.push(components::chip(
                &label,
                None,
                on,
                Msg::Run(RunMsg::EditStep(picked)),
            ));
        }
        left = left.push(field(
            "Model",
            column![
                draft_input("the client's default", &d.model, d, |d, v| d.model = v),
                chips.wrap().vertical_spacing(SP1),
            ]
            .spacing(SP1),
        ));
        right = right.push(field(
            "Verdict",
            draft_seg(
                &[("off", false), ("required", true)],
                d.verdict,
                d,
                |d, v| d.verdict = v,
            ),
        ));
    }
    if !matches!(step.kind, StepKind::Gate { .. }) {
        left = left.push(field(
            "Timeout",
            draft_input("default", &d.timeout, d, |d, v| d.timeout = v),
        ));
        right = right.push(field(
            "Sandbox",
            draft_seg(
                &[("default", None), ("on", Some(true)), ("off", Some(false))],
                d.sandbox,
                d,
                |d, v| d.sandbox = v,
            ),
        ));
        right = right.push(field(
            "Parallel",
            draft_input("group name", &d.parallel, d, |d, v| d.parallel = v),
        ));
        if !d.parallel.trim().is_empty() {
            let joins = [JoinPolicy::Collect, JoinPolicy::AllOk, JoinPolicy::Majority];
            right = right.push(field(
                "Join",
                draft_seg(&joins.map(|j| (ps::join_name(j), j)), d.join, d, |d, v| {
                    d.join = v
                }),
            ));
        }
    }
    let mut targets = vec![NO_STEP.to_string()];
    targets.extend(spec.steps[..idx].iter().map(|s| s.id.clone()));
    let cur = if d.on_fail.is_empty() {
        NO_STEP.to_string()
    } else {
        d.on_fail.clone()
    };
    left = left.push(field(
        "On fail",
        draft_pick(targets, cur, d, |d, v| {
            d.on_fail = if v == NO_STEP { String::new() } else { v };
        }),
    ));

    let dirty = edit.draft != edit.base;
    let save = Msg::Run(RunMsg::SaveStep);
    let mut head = row![
        semi(format!("Step: {}", step.id), T_TITLE, FG),
        container(pill_row).width(Length::Fill),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    if dirty {
        let back = Msg::Run(RunMsg::EditStep(edit.base.clone()));
        head = head.push(btn("Revert", Kind::Quiet, false, None, back));
    }
    head = head.push(
        btn(
            if edit.saving { "Saving…" } else { "Save" },
            Kind::Normal,
            false,
            None,
            save.clone(),
        )
        .on_press_maybe((dirty && !edit.saving).then_some(save)),
    );
    let mut body = column![head, row![left, right].spacing(SP5)].spacing(SP3);
    let error = (!edit.error.is_empty()).then_some((SessionState::Error, &edit.error));
    let issues = (app.runs.preview_issues.iter()).map(|m| (SessionState::Waiting, m));
    for (mark, msg) in error.into_iter().chain(issues) {
        body = body.push(
            row![components::state_mark(mark), t(msg.clone(), T_META, FG_2)]
                .spacing(SP_S)
                .align_y(Alignment::Center),
        );
    }
    Some(
        boxed(body, RAISED, theme::LINE_2, R_L)
            .padding(SP3)
            .width(Length::Fill)
            .into(),
    )
}

fn pipeline<'a>(app: &'a App, p: &'a ProjectState, name: &str, spec: &Pipeline) -> El<'a> {
    let edit = btn(
        "Edit TOML",
        Kind::Normal,
        false,
        None,
        Msg::Window(WindowMsg::OpenUrl(crate::app::toml_path(&p.path, name))),
    );
    let chain = spec
        .steps
        .iter()
        .map(|s| s.id.as_str())
        .collect::<Vec<_>>()
        .join(" → ");
    let start = Msg::Run(RunMsg::Start {
        project: p.key(),
        pipeline: name.to_string(),
        trust: false,
    });
    let ready = !app.runs.task.trim().is_empty() && !app.runs.starting;
    let task = text_input("Task for the next run", &app.runs.task)
        .on_input(|x| Msg::Run(RunMsg::Task(x)))
        .on_submit_maybe(ready.then(|| start.clone()))
        .size(T_BODY)
        .padding([SP1, SP3])
        .width(320)
        .style(|_, s| components::input_style(s));
    let run = btn(
        if app.runs.starting {
            "Starting…"
        } else {
            "Run"
        },
        Kind::Normal,
        false,
        None,
        start.clone(),
    )
    .on_press_maybe(ready.then_some(start));
    let head_acts = row![
        edit,
        btn(
            "Delete…",
            Kind::Danger,
            false,
            None,
            Msg::Run(RunMsg::DeletePipelineOpen {
                project: p.key(),
                name: name.to_string(),
            }),
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    let head = row![
        column![
            semi(name.to_string(), T_PAGE, FG),
            row![
                t(chain, T_META, FG_2),
                components::fit(
                    format!(".protoagent/pipelines/{name}.toml"),
                    T_META,
                    FG_3,
                    theme::MONO
                ),
            ]
            .spacing(SP3)
            .width(Length::Fill)
        ]
        .spacing(SP1)
        .width(Length::Fill),
        head_acts,
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    let bar = boxed(
        row![
            t("New run", T_BODY, FG_2),
            container(task).width(Length::Fill),
            run,
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
        RAISED,
        iced::Color::TRANSPARENT,
        R_L,
    )
    .padding(Padding {
        top: SP2,
        right: SP2,
        bottom: SP2,
        left: SP3,
    })
    .width(Length::Fill);
    let graph = components::pipeline_graph(
        &pv::preview_nodes(spec, &p.roles),
        &pv::preview_arcs(spec),
        app.runs.preview_sel,
        |i| {
            Msg::Run(RunMsg::PickPreviewStep(
                p.key(),
                (app.runs.preview_sel != Some(i)).then_some(i),
            ))
        },
    );
    use crate::app::RunFilter;
    let matched: Vec<&Run> = p.runs.iter().filter(|r| r.pipeline.name == name).collect();
    let is_over = |r: &Run| {
        matches!(
            r.state,
            RunState::Done | RunState::Aborted | RunState::Failed
        )
    };
    let finished_count = matched.iter().filter(|r| is_over(r)).count();
    let active_count = matched.len().saturating_sub(finished_count);
    let filter_seg = components::seg(vec![
        (
            format!("All ({})", matched.len()),
            app.runs.run_filter == RunFilter::All,
            Msg::Run(RunMsg::FilterRuns(RunFilter::All)),
        ),
        (
            format!("Active ({active_count})"),
            app.runs.run_filter == RunFilter::Active,
            Msg::Run(RunMsg::FilterRuns(RunFilter::Active)),
        ),
        (
            format!("Finished ({finished_count})"),
            app.runs.run_filter == RunFilter::Finished,
            Msg::Run(RunMsg::FilterRuns(RunFilter::Finished)),
        ),
    ]);
    let mut hdr = row![label("Runs"), filter_seg, space::horizontal()]
        .spacing(SP3)
        .align_y(Alignment::Center);
    if finished_count > 0 {
        let clear_msg = if finished_count == 1 {
            let id = matched
                .iter()
                .find(|r| is_over(r))
                .map(|r| r.id.clone())
                .unwrap_or_default();
            Msg::Run(RunMsg::DeleteOpen {
                project: p.key(),
                run: id,
            })
        } else {
            Msg::Run(RunMsg::ClearFinishedOpen {
                project: p.key(),
                pipeline: Some(name.to_string()),
                count: finished_count,
            })
        };
        hdr = hdr.push(btn("Clear finished…", Kind::Quiet, true, None, clear_msg));
    }
    let visible: Vec<&Run> = matched
        .into_iter()
        .filter(|r| match app.runs.run_filter {
            RunFilter::All => true,
            RunFilter::Active => !is_over(r),
            RunFilter::Finished => is_over(r),
        })
        .collect();
    let body: El = if visible.is_empty() {
        let msg = match app.runs.run_filter {
            RunFilter::All => "No runs yet: type a task and press Run.",
            RunFilter::Active => "No active runs.",
            RunFilter::Finished => "No finished runs.",
        };
        t(msg, T_BODY, FG_3).into()
    } else {
        let mut inner = column![].spacing(0);
        for (i, r) in visible.iter().enumerate() {
            if i > 0 {
                inner = inner.push(components::hline());
            }
            inner = inner.push(run_row_opt(p, r, true, true));
        }
        boxed(inner, RAISED, iced::Color::TRANSPARENT, R_L)
            .padding(SP1)
            .width(Length::Fill)
            .into()
    };
    let runs_section: El = column![hdr, body].spacing(SP2).into();
    let cmds = spec.steps.iter().filter_map(|s| match &s.kind {
        StepKind::Run { run } => Some(
            row![
                container(id(s.id.clone(), FG_2)).width(104),
                components::fit(run.clone(), T_META, FG, theme::MONO),
            ]
            .spacing(SP2)
            .padding([SP1, SP2])
            .into(),
        ),
        _ => None,
    });
    let cmds: Vec<El> = cmds.collect();
    let side_body: El = if cmds.is_empty() {
        t("No commands: agents and gates only.", T_META, FG_3).into()
    } else {
        let mut inner = column![].spacing(0);
        for (i, r) in cmds.into_iter().enumerate() {
            if i > 0 {
                inner = inner.push(components::hline());
            }
            inner = inner.push(r);
        }
        boxed(inner, RAISED, iced::Color::TRANSPARENT, R_L)
            .padding([SP1, SP2])
            .width(Length::Fill)
            .into()
    };
    let side: El = column![label("Run steps"), side_body].spacing(SP2).into();
    let refs = p
        .config
        .pipeline_refs
        .get(name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = column![head].spacing(SP4);
    if let Some(pills) = super::project::config::entity_ref_pills(&p.key(), refs) {
        out = out.push(
            row![label("Entities"), pills]
                .spacing(SP2)
                .align_y(Alignment::Center),
        );
    }
    out = out.push(bar).push(components::scroll_x(graph));
    if let Some(inspector) = app
        .runs
        .preview_sel
        .and_then(|idx| preview_inspector(app, p, name, spec, idx))
    {
        out = out.push(inspector);
    }
    out = out.push(runs_section).push(side);
    if let Some(entities) = super::project::config::project_entities_card(p) {
        out = out.push(entities);
    }
    out.into()
}

/// Compact deterministic facts pulled from a finished/aborted/failed run.
struct RunSummaryFacts {
    done: Vec<String>,
    issues: Vec<String>,
    passed: usize,
    total: usize,
    retries: u32,
}

fn run_summary_facts(r: &Run) -> RunSummaryFacts {
    let mut done = Vec::new();
    let mut issues = Vec::new();
    let mut passed = 0usize;
    let total = r.pipeline.steps.len();
    let mut retries = 0u32;

    for (step, sr) in r.pipeline.steps.iter().zip(&r.steps) {
        if sr.attempt > 1 {
            retries += sr.attempt - 1;
        }
        match &sr.state {
            protoagent_core::pipeline::StepState::Done { .. } => {
                passed += 1;
                let mut parts = vec![step.id.clone()];
                if sr.attempt > 1 {
                    parts.push(format!("{}/{} attempts", sr.attempt, sr.attempt));
                }
                if sr.spend.cost_usd > 0.0 {
                    parts.push(format!("${:.2}", sr.spend.cost_usd));
                }
                if let Some(v) = &sr.verdict {
                    parts.push(if v.ok {
                        "verdict ok".into()
                    } else {
                        "verdict rejected".into()
                    });
                }
                done.push(parts.join(" · "));
            }
            protoagent_core::pipeline::StepState::Failed { reason, .. } => {
                issues.push(format!("{} failed — {reason}", step.id));
            }
            _ => {}
        }
    }
    for h in &r.history {
        if h.event == "returned" && !h.detail.is_empty() {
            issues.push(format!("Returned to {} from {}", h.step, h.detail));
        }
    }
    RunSummaryFacts {
        done,
        issues,
        passed,
        total,
        retries,
    }
}

fn run_docs<'a>(p: &'a ProjectState, r: &Run) -> &'a [(String, String)] {
    p.run_files.get(&r.id).map_or(&[], |f| f.docs.as_slice())
}

fn doc_chip<'a>(name: &str, path: &str) -> El<'a> {
    components::area(
        boxed(
            row![
                components::icon(components::ICON_FILE, theme::ICON_BTN_S, FG_3),
                id(name.to_string(), FG_2),
            ]
            .spacing(SP1)
            .align_y(Alignment::Center),
            theme::OVERLAY,
            theme::LINE,
            theme::R_M,
        )
        .padding([SP1, SP2]),
        false,
        Msg::Window(WindowMsg::OpenUrl(path.to_string())),
    )
    .into()
}

/// Concise outcome bar below the graph on finished/aborted/failed runs.
fn outcome_strip<'a>(p: &'a ProjectState, r: &'a Run, v: &pv::RunView) -> El<'a> {
    let f = run_summary_facts(r);
    let (mark, heading) = match r.state {
        RunState::Done => (SessionState::Done, "Run finished".to_string()),
        RunState::Aborted => {
            let step = r.pipeline.steps.get(r.cursor).map_or("", |s| s.id.as_str());
            if step.is_empty() {
                (SessionState::Done, "Run aborted".to_string())
            } else {
                (SessionState::Error, format!("Aborted at {step}"))
            }
        }
        _ => {
            let step = r.pipeline.steps.get(r.cursor).map_or("", |s| s.id.as_str());
            if step.is_empty() {
                (SessionState::Error, "Run failed".to_string())
            } else {
                (SessionState::Error, format!("Failed at {step}"))
            }
        }
    };
    let why = r
        .history
        .iter()
        .rev()
        .find(|h| h.step.is_empty() && !h.detail.is_empty())
        .map_or("", |h| h.detail.as_str());
    let mut parts = Vec::new();
    if !why.is_empty() {
        parts.push(why.to_string());
    }
    parts.push(format!("{}/{} passed", f.passed, f.total));
    if let Some(cost) = &v.cost {
        parts.push(cost.clone());
    }
    if f.retries > 0 {
        parts.push(format!("{} retries", f.retries));
    }
    let mut inner = row![
        components::state_mark(mark),
        semi(heading, T_BODY, FG),
        t(parts.join(" · "), T_META, FG_2),
        space::horizontal(),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    let docs = run_docs(p, r);
    if let Some((doc_name, doc_path)) = docs
        .iter()
        .find(|(n, _)| n.starts_with("handoff-"))
        .or_else(|| docs.first())
    {
        inner = inner.push(doc_chip(doc_name, doc_path));
    }
    boxed(inner, RAISED, theme::LINE_2, R_L)
        .padding([SP2, SP3])
        .width(Length::Fill)
        .into()
}

/// Segmented Summary / Retro / Docs tabs inside the left panel beside History.
fn summary_tabs<'a>(app: &'a App, p: &'a ProjectState, r: &'a Run) -> El<'a> {
    use crate::app::OverTab;
    let f = run_summary_facts(r);
    let docs = run_docs(p, r);
    let rf = p.run_files.get(&r.id);
    let tabs = components::seg(vec![
        (
            "Summary".into(),
            app.runs.over_tab == OverTab::Summary,
            Msg::Run(RunMsg::OverTab(OverTab::Summary)),
        ),
        (
            "Retro".into(),
            app.runs.over_tab == OverTab::Retro,
            Msg::Run(RunMsg::OverTab(OverTab::Retro)),
        ),
        (
            format!("Docs ({})", docs.len()),
            app.runs.over_tab == OverTab::Docs,
            Msg::Run(RunMsg::OverTab(OverTab::Docs)),
        ),
    ]);
    let mut card = column![tabs, components::hline()].spacing(SP3);
    match app.runs.over_tab {
        OverTab::Summary => {
            let mut body = column![label("Completed steps")].spacing(SP1);
            if f.done.is_empty() {
                body = body.push(t("No completed steps.", T_META, FG_3));
            } else {
                for line in f.done {
                    body = body.push(
                        row![
                            components::state_mark(SessionState::Done),
                            t(line, T_META, FG_2),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center),
                    );
                }
            }
            let mut issues = column![label("Failure & retries")].spacing(SP1);
            if f.issues.is_empty() {
                issues = issues.push(t("No failures or retries.", T_META, FG_3));
            } else {
                for line in f.issues {
                    issues = issues.push(
                        row![
                            components::state_mark(SessionState::Error),
                            t(line, T_META, FG_2),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center),
                    );
                }
            }
            card = card.push(body).push(issues);
            if let Some(s) = rf.filter(|x| !x.summary.is_empty()) {
                card = card.push(components::hline()).push(
                    t(s.summary.clone(), T_META, FG_2)
                        .font(theme::MONO)
                        .wrapping(iced::widget::text::Wrapping::Word),
                );
            }
            let foot = row![
                btn(
                    "Generate summary",
                    Kind::Primary,
                    true,
                    None,
                    Msg::Run(RunMsg::GeneratePostRun {
                        project: p.key(),
                        run: r.id.clone(),
                        retro: false,
                    }),
                ),
                btn(
                    "Open retro",
                    Kind::Quiet,
                    true,
                    None,
                    Msg::Run(RunMsg::OverTab(OverTab::Retro)),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            card = card.push(components::hline()).push(foot);
        }
        OverTab::Retro => {
            let generating = app.runs.retro_generating.contains_key(&r.id);
            if let Some(ret) = rf.filter(|x| !x.retro.is_empty()) {
                card = card.push(
                    t(ret.retro.clone(), T_META, FG_2)
                        .font(theme::MONO)
                        .wrapping(iced::widget::text::Wrapping::Word),
                );
            } else if generating {
                card = card.push(t(
                    "Generating retro.md in background (matching task.md language)...",
                    T_META,
                    FG_2,
                ));
            } else {
                card = card.push(t(
                    "Generate retro.md in the background from this run's handoffs, retries, and failures (matching task.md language).",
                    T_META,
                    FG_2,
                ));
            }
            card = card.push(components::hline()).push(btn(
                if generating {
                    "Generating retro..."
                } else {
                    "Generate retro"
                },
                Kind::Primary,
                !generating,
                None,
                Msg::Run(RunMsg::GeneratePostRun {
                    project: p.key(),
                    run: r.id.clone(),
                    retro: true,
                }),
            ));
        }
        OverTab::Docs => {
            if docs.is_empty() {
                card = card.push(t(
                    "No run documents found on disk yet (task.md, handoff-*.md, summary.md, retro.md).",
                    T_META,
                    FG_3,
                ));
            } else {
                let mut list = column![].spacing(SP2);
                for (name, path) in docs {
                    list = list.push(doc_chip(name, path));
                }
                card = card.push(list);
            }
        }
    }
    boxed(card, RAISED, theme::LINE_2, R_L)
        .padding(SP4)
        .width(Length::Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::pipeline::StepResult;

    #[test]
    fn step_result_text_names_cost_turns_and_what_went_wrong() {
        let mut r = StepResult {
            subtype: "success".into(),
            cost_usd: 0.00536,
            turns: 7,
            ..Default::default()
        };
        assert_eq!(step_result_text(&r), "$0.0054 · 7 turns");
        (r.denials, r.is_error, r.subtype) = (1, true, "error_max_turns".into());
        assert_eq!(
            step_result_text(&r),
            "$0.0054 · 7 turns · 1 denied · error_max_turns"
        );
    }
}
