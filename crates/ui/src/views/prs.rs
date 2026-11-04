//! Pull requests of a session (B4 `prs`): Open / Merged header, search, wide rows, key hints.

use super::*;
use crate::keys_table::Action;
use iced::widget::{column, text_input};
use protoagent_ui_lib::components::*;
use protoagent_ui_lib::theme::*;

pub(super) fn prs<'a>(app: &'a App, project: &'a ProjectKey, session: &'a SessionKey) -> El<'a> {
    let id = session.id.as_str();
    let tab = |icon: &'static str, n: usize, l: &str, on: bool| -> El<'a> {
        let c = if on { FG } else { FG_3 };
        area(
            row![oi(icon, c, 16.0), semi(format!("{n} {l}"), T_BODY, c)]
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
                kbd: true,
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
    let hint = |a: Action, what: &'static str| -> El<'a> {
        row![kbd(&app.keys.label(a)), t(what, T_META, FG_3)]
            .spacing(theme::SP_S)
            .align_y(Alignment::Center)
            .into()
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
        .style(|_, s| text_input::Style {
            background: CANVAS.into(),
            border: iced::Border {
                color: if matches!(s, text_input::Status::Focused { .. }) {
                    FG_3
                } else {
                    LINE_2
                },
                width: 1.0,
                radius: R_M.into(),
            },
            icon: FG_3,
            placeholder: FG_3,
            value: FG,
            selection: LINE_2,
        });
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
        row![
            hint(Action::Merge, "merge"),
            hint(Action::Review, "review"),
            hint(Action::SendCiLog, "send CI log to agent"),
            hint(Action::OpenPr, "open"),
        ]
        .spacing(SP4)
    ]
    .spacing(SP3)
    .padding(SP4)
    .into()
}
