//! Pull requests of a session (B4 `prs`): Open / Merged header, search, wide rows.

use super::*;
use iced::widget::{column, text_input};
use protoagent_ui_lib::components::*;
use protoagent_ui_lib::theme::*;

pub(super) fn prs<'a>(app: &'a App, project: &'a ProjectKey, session: &'a SessionKey) -> El<'a> {
    let id = session.id.as_str();
    let tab = |icon: &'static str, n: usize, l: &str, on: bool| -> El<'a> {
        let c = if on { FG } else { FG_3 };
        area(
            row![oi(icon, c, ICON_L), semi(format!("{n} {l}"), T_BODY, c)]
                .spacing(theme::SP_S)
                .align_y(Alignment::Center),
            false,
            Msg::Pr(PrMsg::MergedTab(icon == "merged")),
        )
        .into()
    };
    let (open, merged) = app.pr_counts(session);
    let head = row![
        tab("pr", open, "Open", !app.prs.merged),
        tab("merged", merged, "Merged", app.prs.merged)
    ]
    .spacing(SP4);
    let list = app.pr_rows(session);
    let rows: Vec<El<'a>> = list
        .iter()
        .enumerate()
        .map(|(i, (v, st))| {
            let o = PrOpt {
                diff: true,
                selected: i == app.prs.sel,
                action_off: adapt::action_off(v, st),
                ..Default::default()
            };
            pr_row(
                v,
                o,
                Msg::Pr(PrMsg::Select(i)),
                adapt::pr_action(v, st, session),
            )
        })
        .collect();
    let body: El<'a> = if rows.is_empty() && open + merged == 0 {
        state_block(Block::Empty {
            title: "No pull requests yet".into(),
            why: "They show up here when the agent opens one.".into(),
            action: None,
        })
    } else {
        scroll(gh_box(Some(head.into()), rows))
    };
    let name = app
        .states
        .get(project)
        .and_then(|p| p.assignments.iter().find(|a| a.id == id))
        .map_or_else(String::new, |a| a.name.clone());
    let search = text_input("Filter by title or #number", &app.prs.query)
        .on_input(|q| Msg::Pr(PrMsg::Query(q)))
        .size(T_BODY)
        .padding([SP1, SP3])
        .width(260)
        .style(|_, s| components::input_style(s));
    column![
        row![
            btn(
                "← Back",
                Kind::Quiet,
                false,
                None,
                Msg::Nav(NavMsg::OpenProject(project.clone()))
            ),
            semi("Pull requests", T_PAGE, FG),
            t(name, T_BODY, FG_3),
            space::horizontal(),
            search
        ]
        .spacing(SP3)
        .align_y(Alignment::Center),
        container(body).height(Length::Fill),
    ]
    .spacing(SP3)
    .padding(SP4)
    .into()
}
