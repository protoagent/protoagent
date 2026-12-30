//! Checks tab: CI runs and jobs, and the selected job's log.

use super::*;
use iced::widget::{column, row};

pub(super) fn checks_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    if ov.checks.is_empty() {
        return container(state_block(Block::Empty {
            title: "No CI checks reported".into(),
            why: "Check runs on the head commit will appear here.".into(),
            action: None,
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into();
    }
    let key = &st.key;
    let mut list = Column::new().spacing(SP_XS).width(Length::Fill);
    for (i, c) in ov.checks.iter().enumerate() {
        let on = st.selected_check == Some(i);
        let sub = if c.workflow.is_empty() {
            c.conclusion.to_lowercase()
        } else {
            format!("{} · {}", c.workflow, c.conclusion.to_lowercase())
        };
        let row_body = row![
            check_run_icon(&c.status, &c.conclusion),
            column![
                fit(c.name.clone(), fs(T_META), FG, SANS_SEMI),
                fit(sub, fs(T_CAP), FG_3, SANS),
            ]
            .spacing(SP_XS)
            .width(Length::Fill),
        ]
        .spacing(SP2)
        .padding([SP2, SP2])
        .align_y(Alignment::Center);
        list = list.push(
            area(
                row_body,
                on,
                Msg::PrViewer(PrViewerMsg::SelectCheck(key.clone(), i)),
            )
            .width(Length::Fill),
        );
    }

    let log_pane: El<'a> = match st.selected_check.and_then(|i| ov.checks.get(i)) {
        Some(c) => {
            let mut bar = row![
                check_run_icon(&c.status, &c.conclusion),
                semi(c.name.clone(), fs(T_BODY), FG),
                space::horizontal(),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            if let Some(run_id) = c.workflow_run_id.filter(|_| {
                matches!(
                    c.conclusion.as_str(),
                    "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "CANCELLED"
                )
            }) {
                bar = bar.push(btn(
                    "Re-run failed",
                    Kind::Normal,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::RerunFailedChecks(key.clone(), run_id)),
                ));
            }
            if let (Some(job_id), Some(_)) = (c.job_id, &st.session) {
                bar = bar.push(btn(
                    "Send log to agent",
                    Kind::Primary,
                    true,
                    None,
                    Msg::PrViewer(PrViewerMsg::SendJobLog(key.clone(), job_id)),
                ));
            }
            if !c.details_url.is_empty() {
                bar = bar.push(icon_btn_s(
                    ICON_EXTERNAL,
                    Kind::Quiet,
                    Msg::Window(WindowMsg::OpenUrl(c.details_url.clone())),
                ));
            }
            let body: El<'a> = match c.job_id {
                None => container(state_block(Block::Empty {
                    title: "External check".into(),
                    why: "Logs are available only for GitHub Actions jobs.".into(),
                    action: (!c.details_url.is_empty()).then(|| {
                        (
                            "Open details",
                            Msg::Window(WindowMsg::OpenUrl(c.details_url.clone())),
                        )
                    }),
                }))
                .padding(SP4)
                .into(),
                Some(job_id) => match st.job_logs.get(&job_id) {
                    None | Some(JobLogLoad::Idle | JobLogLoad::Loading) => {
                        container(state_block(Block::Loading {
                            title: format!("Loading log for job #{job_id}…"),
                        }))
                        .padding(SP4)
                        .into()
                    }
                    Some(JobLogLoad::Error(e)) => container(state_block(Block::Empty {
                        title: "Could not load job log".into(),
                        why: e.clone(),
                        action: None,
                    }))
                    .padding(SP4)
                    .into(),
                    Some(JobLogLoad::Loaded(text)) => {
                        let lines: Vec<El<'a>> = text
                            .lines()
                            .map(|l| t(l.to_string(), fs(T_CAP), FG_2).font(MONO).into())
                            .collect();
                        container(scroll(
                            Column::with_children(lines)
                                .spacing(SP_XS)
                                .padding(SP3)
                                .width(Length::Fill),
                        ))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(|_| surface(TERM_BG, TERM_BG, 0.0))
                        .into()
                    }
                },
            };
            column![
                container(bar)
                    .padding([SP2, SP3])
                    .width(Length::Fill)
                    .style(|_| surface(RAISED, RAISED, 0.0)),
                hline(),
                body,
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        }
        None => container(t("Select a check to inspect its log.", fs(T_META), FG_3))
            .padding(SP4)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
    };

    row![
        container(scroll(container(list).padding(SP1)))
            .width(Length::Fixed(CHECKS_LIST_W))
            .height(Length::Fill),
        vline(),
        log_pane,
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}
