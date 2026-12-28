//! Pipeline runs in the sessions table: grouping, run rows and the step strip.

use super::*;
use iced::widget::column;

/// A line of the sessions table: a pipeline run with the session of the step it is on, or a
/// session of its own.
pub(super) enum Item<'a> {
    Run(&'a Run, Option<&'a Assignment>),
    Session(&'a Assignment),
}

/// Groups step sessions under their run: one run row where its first session stands, the live
/// step's session nested; finished steps' sessions are on the run screen. Live runs with no
/// session (at a gate) lead. A session of an unknown run stays a session.
pub(super) fn items<'a>(runs: &'a [Run], assignments: &'a [Assignment]) -> Vec<Item<'a>> {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for a in assignments {
        let Some(r) = runs.iter().find(|r| !a.run.is_empty() && r.id == a.run) else {
            out.push(Item::Session(a));
            continue;
        };
        if seen.contains(&r.id.as_str()) {
            continue;
        }
        seen.push(&r.id);
        let step =
            live_step(r).and_then(|id| assignments.iter().find(|a| a.id == id && a.run == r.id));
        out.push(Item::Run(r, step));
    }
    let lead = runs
        .iter()
        .filter(|r| matches!(r.state, RunState::Running | RunState::Paused))
        .filter(|r| !seen.contains(&r.id.as_str()))
        .map(|r| Item::Run(r, None));
    lead.chain(out).collect()
}

/// The assignment of the step the run is on, while it has one.
pub(super) fn live_step(r: &Run) -> Option<&str> {
    match &r.steps.get(r.cursor)?.state {
        StepState::Starting { assignment }
        | StepState::Running { assignment, .. }
        | StepState::Failed {
            assignment: Some(assignment),
            ..
        } => Some(assignment),
        _ => None,
    }
}

/// The run's state in the session state words (`pipeline_view::RunView::state`).
pub(in crate::views) fn run_state(state: &str) -> SessionState {
    match state {
        "running" => SessionState::Running,
        "waiting" => SessionState::Waiting,
        "paused" | "failed" => SessionState::Error,
        _ => SessionState::Done,
    }
}

/// The run's title: its task's first line, else its branch, else its id (the task is a
/// file of the run dir, not read from a node).
pub(in crate::views) fn run_title<'a>(p: &'a ProjectState, r: &'a Run) -> &'a str {
    match p.run_files.get(&r.id).map(|f| f.task.as_str()) {
        Some(task) if !task.is_empty() => task,
        _ if r.branch.is_empty() => &r.id,
        _ => &r.branch,
    }
}

/// A run in a narrow list among sessions (the queue, its card, Today), like a session's
/// `Var::Queue` row: state, title, `pipeline · step · time`, project. A click sends `press`.
pub(in crate::views) fn run_line<'a>(p: &'a ProjectState, r: &'a Run, press: Msg) -> El<'a> {
    let v = pv::run_view(r, data::now_secs());
    let step = r.pipeline.steps.get(r.cursor).map_or("", |s| s.id.as_str());
    let main = column![
        components::fit(run_title(p, r), T_BODY, FG, theme::SANS),
        components::fit(
            format!("{} · {step} · {}", r.pipeline.name, v.time),
            T_META,
            FG_2,
            theme::SANS
        ),
    ]
    .spacing(2);
    let line = row![
        components::state_mark(run_state(v.state)),
        container(main).width(Length::Fill),
        id(p.info.name.clone(), FG_3)
    ]
    .spacing(SP3)
    .align_y(Alignment::Center)
    .padding([SP2, SP3]);
    components::area(
        container(line)
            .height(theme::H_ROW)
            .align_y(Alignment::Center),
        false,
        press,
    )
    .width(Length::Fill)
    .into()
}

/// `.rg` of the mockup: state, title, `pipeline · time`, the step strip, age. Opens the run.
/// `narrow`: beside the pipelines sidebar, where the pipeline is known and the age does not line
/// up with the sessions table.
pub(in crate::views) fn run_row<'a>(p: &'a ProjectState, r: &'a Run, narrow: bool) -> El<'a> {
    run_row_opt(p, r, narrow, false)
}

pub(in crate::views) fn run_row_opt<'a>(
    p: &'a ProjectState,
    r: &'a Run,
    narrow: bool,
    with_delete: bool,
) -> El<'a> {
    let now = data::now_secs();
    let v = pv::run_view(r, now);
    let is_over = matches!(
        r.state,
        RunState::Done | RunState::Aborted | RunState::Failed
    );
    let line2: El = if narrow {
        components::fit(v.time, T_META, FG_2, theme::SANS)
    } else {
        row![
            id(r.pipeline.name.clone(), FG_2),
            t(format!("pipeline · {}", v.time), T_META, FG_2)
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into()
    };
    let age_w = if narrow { H_CTL } else { 116.0 + H_CTL };
    let mut main = row![
        components::state_mark(run_state(v.state)),
        column![
            components::fit(run_title(p, r), T_BODY, FG, theme::SANS_SEMI),
            line2
        ]
        .spacing(2)
        .width(Length::Fill),
        strip(r, now),
        container(t(data::ago(&r.created_at), T_META, FG_3)).width(age_w),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center)
    .padding([SP2, SP3]);
    if with_delete && (is_over || r.state == RunState::Paused) {
        main = main.push(components::icon_btn_s(
            components::ICON_TRASH,
            components::Kind::Quiet,
            Msg::Run(crate::app::RunMsg::DeleteOpen {
                project: p.key(),
                run: r.id.clone(),
            }),
        ));
    } else if with_delete {
        main = main.push(space::horizontal().width(theme::H_CTL_S));
    }
    components::area(
        container(main)
            .height(theme::H_ROW)
            .align_y(Alignment::Center),
        false,
        Msg::View(ViewMsg::OpenRun(p.key(), r.id.clone())),
    )
    .width(Length::Fill)
    .into()
}

/// Steps of the strip: (mark, current, label); a pending step has no mark, the current one
/// carries its attempt once it was returned into.
pub(super) fn strip_steps(r: &Run, now: i64) -> Vec<(Option<SessionState>, bool, String)> {
    pv::nodes(r, now)
        .into_iter()
        .map(|n| match n.look {
            pv::Look::Pending => (None, false, n.id),
            pv::Look::Done => (Some(SessionState::Done), false, n.id),
            pv::Look::Current(st) => {
                let label = match n.attempt {
                    Some((a, 0)) => format!("{} {a}", n.id),
                    Some((a, max)) => format!("{} {a}/{max}", n.id),
                    None => n.id,
                };
                (Some(st), true, label)
            }
        })
        .collect()
}

/// `.mini`: step ids in order, the current one raised with its mark and attempt.
pub(super) fn strip<'a>(r: &Run, now: i64) -> El<'a> {
    let mut s = Row::new().align_y(Alignment::Center);
    for (i, (mark, cur, label)) in strip_steps(r, now).into_iter().enumerate() {
        if i > 0 {
            s = s.push(
                container(space::horizontal().width(SP3))
                    .height(1)
                    .style(|_| components::surface(LINE_2, LINE_2, 0.0)),
            );
        }
        let color = match (cur, mark) {
            (true, _) => FG,
            (false, Some(_)) => FG_2,
            (false, None) => FG_3,
        };
        let mut step = Row::new().spacing(theme::SP_S).align_y(Alignment::Center);
        if let Some(m) = mark {
            step = step.push(components::state_mark(m));
        }
        step = step.push(if cur {
            semi(label, T_META, color)
        } else {
            t(label, T_META, color)
        });
        s = s.push(
            container(step)
                .height(theme::H_CTL_S)
                .padding([0.0, SP2])
                .align_y(Alignment::Center)
                .style(move |_| {
                    if cur {
                        components::surface(RAISED, RAISED, R_M)
                    } else {
                        container::Style::default()
                    }
                }),
        );
    }
    s.into()
}
