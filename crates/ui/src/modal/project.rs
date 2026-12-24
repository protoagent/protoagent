//! Project and run modal bodies: trust, reject, forget, run delete, budget and init.

use super::*;
use iced::widget::column;

pub(super) fn trust_body<'a>(
    project: &ProjectKey,
    pipeline: &str,
    commands: &str,
) -> Element<'a, Msg> {
    // the daemon's first line says why; the rest are the commands, one per line
    let (why, list) = commands.split_once('\n').unwrap_or((commands, ""));
    let list = column(
        list.lines()
            .map(|l| t(l.trim().to_string(), T_META, FG).font(theme::MONO).into()),
    )
    .spacing(SP_XS);
    column![
        semi(format!("Trust the {pipeline} pipeline?"), T_TITLE, FG),
        para(vec![(why.to_string(), FG_2)]),
        boxed(scrollable(list).height(Length::Shrink), CANVAS, LINE, R_M)
            .padding([SP2, SP3])
            .width(Length::Fill)
            .max_height(240),
        para(vec![(
            "They run in this project's folder with your rights. You are asked again when the file or a step script changes."
                .into(),
            FG_2
        )]),
        buttons(
            "Cancel",
            btn(
                "Trust and run",
                B::Primary,
                false,
                None,
                Msg::Run(RunMsg::Start {
                    project: project.clone(),
                    pipeline: pipeline.to_string(),
                    trust: true,
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

pub(super) fn reject_body<'a>(project: &ProjectKey, run: &str, f: &Fields) -> Element<'a, Msg> {
    let submit = Msg::Run(RunMsg::Action {
        project: project.clone(),
        run: run.to_string(),
        verb: RunVerb::Reject,
        reason: f.name.clone(),
    });
    column![
        semi("Reject", T_TITLE, FG),
        para(vec![(
            "The run goes back to the step before the gate with this reason as feedback.".into(),
            FG_2
        )]),
        column![
            label("Reason"),
            input("what to change", &f.name, |m| Msg::Modal(ModalMsg::Name(m)))
                .id(INPUT_ID)
                .on_submit(submit.clone()),
        ]
        .spacing(SP1),
        buttons(
            "Cancel",
            btn("Reject", B::Primary, false, None, submit).into()
        ),
    ]
    .spacing(SP3)
    .into()
}

pub(super) fn forget_body<'a>(project: &ProjectKey, name: &str) -> Element<'a, Msg> {
    column![
        row![
            components::icon(components::ICON_TRASH, 15.0, FG_2),
            semi("Remove project?", T_TITLE, FG),
        ]
        .spacing(SP2)
        .align_y(iced::Alignment::Center),
        para(vec![
            (name.to_string(), FG),
            (
                " leaves the project list. Its folder, sessions and history stay on disk; open the folder again to bring it back."
                    .into(),
                FG_2
            ),
        ]),
        hline(),
        buttons(
            "Cancel",
            btn(
                "Remove",
                B::Danger,
                false,
                None,
                Msg::Nav(NavMsg::Forget(project.clone()))
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

pub(super) fn run_delete_body<'a>(project: &ProjectKey, run: &str) -> Element<'a, Msg> {
    column![
        semi("Delete run?", T_TITLE, FG),
        para(vec![
            (format!("Run {run}"), FG),
            (
                " will be removed with its step sessions, handoffs and history. Its worktree is removed too unless it holds unsaved work."
                    .into(),
                FG_2
            ),
        ]),
        buttons(
            "Cancel",
            btn(
                "Delete",
                B::Danger,
                false,
                None,
                Msg::Run(RunMsg::Delete {
                    project: project.clone(),
                    run: run.to_string(),
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

/// Confirmation for deleting a pipeline TOML file.
pub(super) fn pipeline_delete_body<'a>(project: &ProjectKey, name: &str) -> Element<'a, Msg> {
    column![
        semi("Delete pipeline?", T_TITLE, FG),
        para(vec![
            (format!(".protoagent/pipelines/{name}.toml"), FG),
            (
                " will be removed. Existing runs stay until you clear them.".into(),
                FG_2
            ),
        ]),
        buttons(
            "Cancel",
            btn(
                "Delete",
                B::Danger,
                false,
                None,
                Msg::Run(RunMsg::DeletePipeline {
                    project: project.clone(),
                    name: name.to_string(),
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

/// Confirmation for deleting all finished/aborted/failed runs (for a pipeline or whole project).
pub(super) fn runs_clear_body<'a>(
    project: &ProjectKey,
    pipeline: Option<&str>,
    count: usize,
) -> Element<'a, Msg> {
    let noun = if count == 1 { "run" } else { "runs" };
    let scope = match pipeline {
        Some(name) => format!(" for pipeline {name}"),
        None => " in this project".to_string(),
    };
    column![
        semi("Clear finished runs?", T_TITLE, FG),
        para(vec![
            (format!("{count} finished {noun}{scope}"), FG),
            (
                " will be removed with their step sessions, handoffs and history. Active runs stay untouched."
                    .into(),
                FG_2
            ),
        ]),
        buttons(
            "Cancel",
            btn(
                "Clear finished",
                B::Danger,
                false,
                None,
                Msg::Run(RunMsg::ClearFinished {
                    project: project.clone(),
                    pipeline: pipeline.map(String::from),
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

pub(super) fn budget_body<'a>(
    project: &ProjectKey,
    agent: &str,
    peak_mb: u64,
    limit: Option<&str>,
    high: &str,
    max: &str,
) -> Element<'a, Msg> {
    column![
        semi("Suggest a memory budget", T_TITLE, FG),
        para(vec![
            ("Observed peak over recorded runs: ".into(), FG_2),
            (format!("{peak_mb} MB"), FG),
            (format!(" (limit: {}).", limit.unwrap_or("none")), FG_2),
        ]),
        boxed(
            column![
                t(format!("memory.high = \"{high}\""), T_META, FG_2),
                row![
                    t(format!("memory.max  = \"{max}\""), T_META, FG_2),
                    t("  # peak + headroom", T_META, FG_3),
                ],
            ]
            .spacing(SP_XS),
            CANVAS,
            LINE,
            R_M,
        )
        .padding([SP2, SP3])
        .width(Length::Fill),
        para(vec![
            ("Will be written to the project profile ".into(), FG_2),
            (format!(".protoagent/agents.d/budget-{agent}.toml"), FG),
            (". Applies on next start.".into(), FG_2),
        ]),
        buttons(
            "Later",
            btn(
                "Apply in one click",
                B::Primary,
                false,
                None,
                Msg::Session(SessionMsg::BudgetApply {
                    project: project.clone(),
                    agent: agent.to_string(),
                    high: high.to_string(),
                    max: max.to_string(),
                })
            )
            .into()
        ),
    ]
    .spacing(SP3)
    .into()
}

pub(super) fn init_body<'a>(project: &ProjectKey, f: &Fields) -> Element<'a, Msg> {
    let submit = Msg::Nav(NavMsg::InitProject {
        project: project.clone(),
        name: f.name.clone(),
        desc: f.desc.clone(),
    });
    column![
        semi("Initialize project", T_TITLE, FG),
        para(vec![
            ("No ".into(), FG_2),
            (".protoagent/".into(), FG),
            (" marker in ".into(), FG_2),
            (project.path.clone(), FG),
            (
                ". Create it — open a folder, see its sessions.".into(),
                FG_2
            ),
        ]),
        column![
            label("Name (prefilled from the folder name)"),
            input("name", &f.name, |m| Msg::Modal(ModalMsg::Name(m))).id(INPUT_ID),
        ]
        .spacing(SP1),
        column![
            label("Description (optional)"),
            input("…", &f.desc, |m| Msg::Modal(ModalMsg::Desc(m))).on_submit(submit.clone()),
        ]
        .spacing(SP1),
        buttons(
            "Cancel",
            btn("Initialize", B::Primary, false, None, submit).into()
        ),
    ]
    .spacing(SP3)
    .into()
}
