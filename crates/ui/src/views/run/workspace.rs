//! Run screen workspace chrome: sibling run switcher, inline `New run` drawer, unified live and
//! finished status strip, tabbed workspace card, inline document preview, and clickable history.

use super::{act, panel, run_state, step_result_text, task, terminal};
use crate::app::RunMsg;
use crate::data::SessionState;
use crate::views::*;
use components::{boxed, btn, id, label, semi, t, Kind};
use iced::widget::column;
use protoagent_core::pipeline::{Run, RunState, StepState};
use protoagent_protocol::RunVerb;
use protoagent_ui_lib::pipeline_view as pv;
use theme::{FG, FG_2, FG_3, RAISED, R_L, SP1, SP2, SP3, SP4, SP5, SP_S, T_BODY, T_META};

/// Width of the document list inside the inline `Docs` viewer.
const DOC_LIST_W: f32 = 220.0;
/// Maximum number of sibling run pills shown in the breadcrumb switcher.
const MAX_SWITCHER_RUNS: usize = 5;
/// Maximum character length of a branch label inside a run switcher pill.
const MAX_BRANCH_CHARS: usize = 20;

/// Compact deterministic facts pulled from a run.
struct RunSummaryFacts {
    done: Vec<(usize, String)>,
    issues: Vec<(Option<usize>, String)>,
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

    for (i, (step, sr)) in r.pipeline.steps.iter().zip(&r.steps).enumerate() {
        if sr.attempt > 1 {
            retries += sr.attempt - 1;
        }
        match &sr.state {
            StepState::Done { .. } => {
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
                done.push((i, parts.join(" · ")));
            }
            StepState::Failed { reason, .. } => {
                issues.push((Some(i), format!("{} failed — {reason}", step.id)));
            }
            _ => {}
        }
    }
    for h in &r.history {
        if h.event == "returned" && !h.detail.is_empty() {
            let idx = r.pipeline.steps.iter().position(|s| s.id == h.step);
            issues.push((idx, format!("Returned to {} from {}", h.step, h.detail)));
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

pub(super) fn run_docs<'a>(p: &'a ProjectState, r: &Run) -> &'a [(String, String)] {
    p.run_files.get(&r.id).map_or(&[], |f| f.docs.as_slice())
}

pub(super) fn doc_chip<'a>(p: &'a ProjectState, name: &str, path: &str) -> El<'a> {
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
        Msg::Run(RunMsg::OpenDoc {
            project: p.key(),
            name: name.to_string(),
            path: path.to_string(),
        }),
    )
    .into()
}

/// Character-safe label for a run switcher pill (never slices mid-codepoint on Unicode branches).
fn short_branch_label(branch: &str, id: &str) -> String {
    match branch.strip_prefix("pa/") {
        Some(b) if !b.is_empty() => {
            let mut chars = b.chars();
            let head: String = chars.by_ref().take(MAX_BRANCH_CHARS).collect();
            if chars.next().is_some() {
                format!("{head}…")
            } else {
                head
            }
        }
        _ => id.chars().take(8).collect(),
    }
}

/// Compact switcher pills for sibling runs of the same pipeline (active first, up to 5).
pub(super) fn run_switcher<'a>(p: &'a ProjectState, current: &'a Run, now: i64) -> Option<El<'a>> {
    let mut siblings: Vec<&Run> = p
        .runs
        .iter()
        .filter(|x| x.pipeline.name == current.pipeline.name)
        .collect();
    if siblings.len() < 2 {
        return None;
    }
    siblings.sort_by_key(|x| {
        (
            !matches!(x.state, RunState::Running | RunState::Paused),
            x.id != current.id,
        )
    });
    siblings.truncate(MAX_SWITCHER_RUNS);
    let mut pills = Row::new().spacing(SP1).align_y(Alignment::Center);
    for other in siblings {
        let active = other.id == current.id;
        let st = run_state(pv::run_view(other, now).state);
        let label_text = short_branch_label(&other.branch, &other.id);
        let face = boxed(
            row![
                components::state_mark(st),
                id(label_text, if active { FG } else { FG_2 }),
            ]
            .spacing(SP_S)
            .align_y(Alignment::Center),
            if active { theme::OVERLAY } else { RAISED },
            if active { theme::DECOR } else { theme::LINE },
            theme::R_M,
        )
        .padding([SP1, SP2]);
        if active {
            pills = pills.push(face);
        } else {
            pills = pills.push(components::area(
                face,
                false,
                Msg::View(ViewMsg::OpenRun(p.key(), other.id.clone())),
            ));
        }
    }
    Some(pills.into())
}

/// Inline New run composer drawer right below the run screen header.
pub(super) fn new_run_drawer<'a>(app: &'a App, p: &'a ProjectState, pipeline: &str) -> El<'a> {
    let start = Msg::Run(RunMsg::Start {
        project: p.key(),
        pipeline: pipeline.to_string(),
        trust: false,
    });
    let (composer, popup) = task::composer(app, p, start);
    let mut inner = column![
        row![
            semi(format!("New run · {pipeline}"), T_BODY, FG),
            space::horizontal(),
            btn(
                "Cancel",
                Kind::Quiet,
                true,
                None,
                Msg::Run(RunMsg::ToggleNewRun { prefill: None }),
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
        composer,
    ]
    .spacing(SP2);
    if let Some(pop) = popup {
        inner = inner.push(pop);
    }
    boxed(inner, RAISED, theme::LINE_2, R_L)
        .padding(SP3)
        .width(Length::Fill)
        .into()
}

/// Unified live progress / decision strip right below the graph for both active and finished runs.
pub(super) fn status_strip<'a>(
    app: &'a App,
    p: &'a ProjectState,
    r: &'a Run,
    v: &pv::RunView,
    nodes: &[pv::NodeView],
    is_over: bool,
) -> El<'a> {
    let f = run_summary_facts(r);
    let docs = run_docs(p, r);
    let latest_doc = docs
        .iter()
        .find(|(n, _)| n.starts_with("handoff-"))
        .or_else(|| docs.first());

    let mut inner = Row::new().spacing(SP3).align_y(Alignment::Center);
    if !is_over {
        let cur_idx = r.cursor.min(r.pipeline.steps.len().saturating_sub(1));
        let step_id = r.pipeline.steps.get(cur_idx).map_or("", |s| s.id.as_str());
        let step_state = r.steps.get(cur_idx).map(|s| &s.state);
        match (r.state, step_state) {
            (RunState::Running, Some(StepState::Gate { .. })) => {
                let since = nodes
                    .get(cur_idx)
                    .map(|n| n.line2.clone())
                    .unwrap_or_default();
                inner = inner
                    .push(components::state_mark(SessionState::Waiting))
                    .push(semi(format!("Waiting at {step_id}"), T_BODY, FG))
                    .push(t(since, T_META, FG_2))
                    .push(space::horizontal());
                if let Some((doc_name, doc_path)) = latest_doc {
                    inner = inner.push(doc_chip(p, doc_name, doc_path));
                }
                inner = inner
                    .push(btn(
                        "Reject…",
                        Kind::Normal,
                        true,
                        None,
                        Msg::Run(RunMsg::RejectOpen {
                            project: p.key(),
                            run: r.id.clone(),
                        }),
                    ))
                    .push(btn(
                        "Approve",
                        Kind::Primary,
                        true,
                        None,
                        act(p, r, RunVerb::Approve),
                    ));
            }
            (RunState::Paused, _) => {
                inner = inner
                    .push(components::state_mark(SessionState::Error))
                    .push(semi(format!("Paused at {step_id}"), T_BODY, FG))
                    .push(t(
                        format!("{}/{} passed · {}", f.passed, f.total, v.time),
                        T_META,
                        FG_2,
                    ))
                    .push(space::horizontal())
                    .push(btn(
                        "Resume",
                        Kind::Primary,
                        true,
                        None,
                        act(p, r, RunVerb::Resume),
                    ));
            }
            (RunState::Running, Some(StepState::Failed { .. })) => {
                inner = inner
                    .push(components::state_mark(SessionState::Error))
                    .push(semi(format!("Step {step_id} failed"), T_BODY, FG))
                    .push(t(
                        format!("{}/{} passed · {}", f.passed, f.total, v.time),
                        T_META,
                        FG_2,
                    ))
                    .push(space::horizontal())
                    .push(btn(
                        "Skip",
                        Kind::Normal,
                        true,
                        None,
                        act(p, r, RunVerb::Skip),
                    ))
                    .push(btn(
                        "Retry",
                        Kind::Primary,
                        true,
                        None,
                        act(p, r, RunVerb::Retry),
                    ));
            }
            _ => {
                let mut parts = vec![
                    format!("step {}/{}", cur_idx + 1, f.total.max(1)),
                    v.time.clone(),
                ];
                if let Some(cost) = &v.cost {
                    parts.push(cost.clone());
                }
                inner = inner
                    .push(components::state_mark(SessionState::Running))
                    .push(semi(format!("Running {step_id}"), T_BODY, FG))
                    .push(t(parts.join(" · "), T_META, FG_2))
                    .push(space::horizontal());
                if let Some((doc_name, doc_path)) = latest_doc {
                    inner = inner.push(doc_chip(p, doc_name, doc_path));
                }
                let showing_now =
                    app.runs.sel.is_none() && app.runs.over_tab == crate::app::OverTab::Summary;
                if !showing_now {
                    if let Some(s) = pv::step_session(r, cur_idx) {
                        inner = inner.push(btn(
                            "Open terminal",
                            Kind::Normal,
                            true,
                            None,
                            terminal(p, s),
                        ));
                    }
                }
            }
        }
        return boxed(inner, RAISED, theme::LINE_2, R_L)
            .padding([SP2, SP3])
            .width(Length::Fill)
            .into();
    }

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
    inner = inner
        .push(components::state_mark(mark))
        .push(semi(heading, T_BODY, FG))
        .push(t(parts.join(" · "), T_META, FG_2))
        .push(space::horizontal());
    if let Some((doc_name, doc_path)) = latest_doc {
        inner = inner.push(doc_chip(p, doc_name, doc_path));
    }
    inner = inner.push(btn(
        "Open retro",
        Kind::Quiet,
        true,
        None,
        Msg::Run(RunMsg::OverTab(crate::app::OverTab::Retro)),
    ));
    let inspecting_step = app.runs.sel.is_some() || app.runs.over_tab == crate::app::OverTab::Step;
    inner = inner.push(btn(
        "Generate summary",
        if inspecting_step {
            Kind::Normal
        } else {
            Kind::Primary
        },
        true,
        None,
        Msg::Run(RunMsg::GeneratePostRun {
            project: p.key(),
            run: r.id.clone(),
            retro: false,
        }),
    ));
    boxed(inner, RAISED, theme::LINE_2, R_L)
        .padding([SP2, SP3])
        .width(Length::Fill)
        .into()
}

/// Clickable history rows (oldest first: time, step or `run`, event). A headless step's last
/// handoff or failure also says what its `claude -p` reported.
fn history_rows<'a>(app: &'a App, p: &'a ProjectState, r: &Run) -> El<'a> {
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
        let step_idx = if h.step.is_empty() {
            None
        } else {
            r.pipeline.steps.iter().position(|s| s.id == h.step)
        };
        let selected = step_idx.is_some() && app.runs.sel == step_idx;
        let step: El = if h.step.is_empty() {
            t("run", T_META, FG_2).into()
        } else {
            id(h.step.clone(), if selected { FG } else { FG_2 }).into()
        };
        let line = row![
            container(t(data::clock(&h.at), T_META, FG_3)).width(44),
            container(step).width(84),
            components::fit(what, T_META, if selected { FG } else { FG_2 }, theme::SANS),
        ]
        .spacing(SP2)
        .padding([SP1, SP2]);
        if let Some(idx) = step_idx {
            components::area(
                line.width(Length::Fill),
                selected,
                Msg::Run(RunMsg::Pick(Some(idx))),
            )
            .width(Length::Fill)
            .into()
        } else {
            line.into()
        }
    });
    column(rows).spacing(1).into()
}

/// Full-width unified workspace card for both active (`Now | Step | Docs | History`)
/// and finished (`Summary | Step | Retro | Docs | History`) runs.
pub(super) fn workspace_tabs<'a>(
    app: &'a App,
    p: &'a ProjectState,
    r: &'a Run,
    nodes: &[pv::NodeView],
    is_over: bool,
) -> El<'a> {
    use crate::app::OverTab;
    let f = run_summary_facts(r);
    let docs = run_docs(p, r);
    let rf = p.run_files.get(&r.id);
    let active_tab = if app.runs.sel.is_some() && app.runs.over_tab == OverTab::Summary {
        OverTab::Step
    } else if !is_over && app.runs.over_tab == OverTab::Retro {
        OverTab::Summary
    } else {
        app.runs.over_tab
    };
    let mut tab_items = vec![(
        if is_over { "Summary" } else { "Now" }.into(),
        active_tab == OverTab::Summary,
        Msg::Run(RunMsg::OverTab(OverTab::Summary)),
    )];
    if is_over || app.runs.sel.is_some() {
        let step_label = match app.runs.sel.and_then(|i| r.pipeline.steps.get(i)) {
            Some(s) => format!("Step: {}", s.id),
            None => "Step".into(),
        };
        tab_items.push((
            step_label,
            active_tab == OverTab::Step,
            Msg::Run(RunMsg::OverTab(OverTab::Step)),
        ));
    }
    if is_over {
        tab_items.push((
            "Retro".into(),
            active_tab == OverTab::Retro,
            Msg::Run(RunMsg::OverTab(OverTab::Retro)),
        ));
    }
    tab_items.push((
        format!("Docs ({})", docs.len()),
        active_tab == OverTab::Docs,
        Msg::Run(RunMsg::OverTab(OverTab::Docs)),
    ));
    tab_items.push((
        format!("History ({})", r.history.len()),
        active_tab == OverTab::History,
        Msg::Run(RunMsg::OverTab(OverTab::History)),
    ));
    let tabs = components::seg(tab_items);
    let mut card = column![tabs, components::hline()].spacing(SP3);
    match active_tab {
        OverTab::Summary if !is_over => {
            card = card.push(panel(app, p, r, nodes, None, false));
        }
        OverTab::Summary => {
            let mut body = column![label("Completed steps")].spacing(SP1);
            if f.done.is_empty() {
                body = body.push(t("No completed steps.", T_META, FG_3));
            } else {
                for (idx, line) in f.done {
                    let item = row![
                        components::state_mark(SessionState::Done),
                        container(t(line, T_META, FG_2)).width(Length::Fill),
                        t("›", T_BODY, FG_3),
                    ]
                    .spacing(SP2)
                    .padding([SP1, SP2])
                    .align_y(Alignment::Center);
                    body = body.push(
                        components::area(item, false, Msg::Run(RunMsg::Pick(Some(idx))))
                            .width(Length::Fill),
                    );
                }
            }
            let mut issues = column![label("Failure & retries")].spacing(SP1);
            if f.issues.is_empty() {
                issues = issues.push(t("No failures or retries.", T_META, FG_3));
            } else {
                for (idx, line) in f.issues {
                    let item = row![
                        components::state_mark(SessionState::Error),
                        container(t(line, T_META, FG_2)).width(Length::Fill),
                        t("›", T_BODY, FG_3),
                    ]
                    .spacing(SP2)
                    .padding([SP1, SP2])
                    .align_y(Alignment::Center);
                    if let Some(i) = idx {
                        issues = issues.push(
                            components::area(item, false, Msg::Run(RunMsg::Pick(Some(i))))
                                .width(Length::Fill),
                        );
                    } else {
                        issues = issues.push(item);
                    }
                }
            }
            card = card.push(
                row![
                    container(body).width(Length::FillPortion(1)),
                    container(issues).width(Length::FillPortion(1)),
                ]
                .spacing(SP5),
            );
            if let Some(s) = rf.filter(|x| !x.summary.is_empty()) {
                card = card.push(components::hline()).push(
                    t(s.summary.clone(), T_META, FG_2)
                        .font(theme::MONO)
                        .wrapping(iced::widget::text::Wrapping::Word),
                );
            }
        }
        OverTab::Step => {
            let pick = app.runs.sel.or(Some(r.cursor));
            card = card.push(panel(app, p, r, nodes, pick, false));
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
                let list = column(docs.iter().map(|(name, path)| -> El<'a> {
                    let active = app
                        .runs
                        .doc_open
                        .as_ref()
                        .is_some_and(|(_, open_path)| open_path == path);
                    let row_face = row![
                        components::icon(
                            components::ICON_FILE,
                            theme::ICON_BTN_S,
                            if active { FG } else { FG_3 }
                        ),
                        components::fit(
                            name.clone(),
                            T_META,
                            if active { FG } else { FG_2 },
                            theme::MONO
                        ),
                    ]
                    .spacing(SP2)
                    .padding([SP1, SP2])
                    .align_y(Alignment::Center);
                    components::area(
                        row_face.width(Length::Fill),
                        active,
                        Msg::Run(RunMsg::OpenDoc {
                            project: p.key(),
                            name: name.clone(),
                            path: path.clone(),
                        }),
                    )
                    .width(Length::Fill)
                    .into()
                }))
                .spacing(1);
                let preview: El = if let Some((open_name, open_path)) = &app.runs.doc_open {
                    let body: El = match &app.runs.doc_body {
                        None => t("Loading…", T_META, FG_3).into(),
                        Some(Ok(text)) if text.is_empty() => {
                            t("Document is empty.", T_META, FG_3).into()
                        }
                        Some(Ok(text)) => t(text.clone(), T_META, FG_2)
                            .font(theme::MONO)
                            .wrapping(iced::widget::text::Wrapping::Word)
                            .into(),
                        Some(Err(err)) => row![
                            components::state_mark(SessionState::Error),
                            t(err.clone(), T_META, FG_2)
                                .wrapping(iced::widget::text::Wrapping::Word),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center)
                        .into(),
                    };
                    boxed(
                        column![
                            row![
                                id(open_name.clone(), FG),
                                space::horizontal(),
                                btn(
                                    "Open externally",
                                    Kind::Quiet,
                                    true,
                                    None,
                                    Msg::Window(WindowMsg::OpenUrl(open_path.clone())),
                                ),
                            ]
                            .spacing(SP2)
                            .align_y(Alignment::Center),
                            components::hline(),
                            body,
                        ]
                        .spacing(SP2),
                        theme::CANVAS,
                        theme::LINE,
                        R_L,
                    )
                    .padding(SP3)
                    .width(Length::Fill)
                    .into()
                } else {
                    boxed(
                        t("Select a document to preview it here.", T_META, FG_3),
                        theme::CANVAS,
                        theme::LINE,
                        R_L,
                    )
                    .padding(SP4)
                    .width(Length::Fill)
                    .into()
                };
                card = card.push(
                    row![container(list).width(DOC_LIST_W), preview]
                        .spacing(SP3)
                        .align_y(Alignment::Start),
                );
            }
        }
        OverTab::History => {
            card = card.push(history_rows(app, p, r));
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

    #[test]
    fn short_branch_label_handles_utf8_and_long_names() {
        assert_eq!(short_branch_label("pa/fix-bug", "1234567890"), "fix-bug");
        assert_eq!(
            short_branch_label("pa/abcdefghijklmnopqrstuvwxyz", "1234567890"),
            "abcdefghijklmnopqrst…"
        );
        assert_eq!(
            short_branch_label("pa/фича-прогона-с-очень-длинным-именем", "1234567890"),
            "фича-прогона-с-очень…"
        );
        assert_eq!(short_branch_label("", "abcdef123456"), "abcdef12");
        assert_eq!(short_branch_label("pa/", "abcdef123456"), "abcdef12");
    }
}
