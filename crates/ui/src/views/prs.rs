//! Pull requests of a session (B4 `prs`): Open / Merged header, search, wide rows.

use super::*;
use crate::app::PrMenuAt;
use crate::NodeId;
use iced::widget::{column, text_input};
use protoagent_ui_lib::components::*;
use protoagent_ui_lib::theme::*;

pub(super) fn prs<'a>(app: &'a App, project: &'a ProjectKey, session: &'a SessionKey) -> El<'a> {
    let id = session.id.as_str();
    let tab = |icon: &'static str, n: usize, l: &str, on: bool| -> El<'a> {
        let c = if on { FG } else { FG_3 };
        let bg = if on {
            OVERLAY
        } else {
            iced::Color::TRANSPARENT
        };
        let bd = if on { LINE_2 } else { iced::Color::TRANSPARENT };
        let inner = row![oi(icon, c, ICON_L), semi(format!("{n} {l}"), T_BODY, c)]
            .spacing(theme::SP_S)
            .align_y(Alignment::Center);
        area(
            container(inner)
                .padding([SP1, SP2])
                .style(move |_| surface(bg, bd, R_M)),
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
    .spacing(SP2);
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
            let row_el = pr_row(
                v,
                o,
                Msg::Pr(PrMsg::Select(i)),
                adapt::pr_action(v, st, session),
            );
            pr_row_menu(
                app,
                PrMenuAt::Prs,
                &st.url,
                session.node.clone(),
                Some(session.clone()),
                row_el,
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
    let search_inner = text_input("Filter by title or #number", &app.prs.query)
        .on_input(|q| Msg::Pr(PrMsg::Query(q)))
        .size(T_BODY)
        .padding([SP1, SP1])
        .width(230)
        .style(|_, s| {
            let mut st = components::input_style(s);
            st.background = iced::Background::Color(iced::Color::TRANSPARENT);
            st.border.color = iced::Color::TRANSPARENT;
            st
        });
    let search = boxed(
        row![icon(ICON_SEARCH, 14.0, FG_3), search_inner]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .padding([0.0, SP2]),
        CANVAS,
        LINE_2,
        R_M,
    );
    let back = icon_btn(
        ICON_BACK,
        Kind::Quiet,
        Msg::Nav(NavMsg::OpenProject(project.clone())),
    );
    column![
        row![
            back,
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

/// Wraps a PR row with a right-click context menu: open in browser, open here, copy link.
pub(in crate::views) fn pr_row_menu<'a>(
    app: &'a App,
    at: PrMenuAt,
    url: &str,
    node: NodeId,
    session: Option<SessionKey>,
    row_el: El<'a>,
) -> El<'a> {
    let key = (at, url.to_string());
    let open = app.prs.menu.as_ref() == Some(&key);
    let trigger = iced::widget::mouse_area(row_el).on_right_press(Msg::Pr(PrMsg::Menu(Some(key))));
    let menu =
        open.then(|| pr_context_menu(node, url.to_string(), session, app.pr_viewer_mod_hint()));
    crate::w::popover(trigger, menu, Msg::Pr(PrMsg::Menu(None)))
}

fn pr_context_menu<'a>(
    node: NodeId,
    url: String,
    session: Option<SessionKey>,
    mod_hint: &'static str,
) -> El<'a> {
    let open_browser = Msg::Pr(PrMsg::OpenInBrowser(url.clone()));
    let open_here = Msg::Pr(PrMsg::OpenInViewer {
        node,
        url: url.clone(),
        session,
        workdir: String::new(),
    });
    let copy_link = Msg::Pr(PrMsg::CopyLink(url));

    let item =
        |label: &'static str, ic: &'static str, hint: Option<&'static str>, msg: Msg| -> El<'a> {
            let mut r = row![icon(ic, 14.0, FG_2), t(label, T_META, FG)]
                .spacing(SP2)
                .align_y(Alignment::Center);
            if let Some(h) = hint {
                r = r
                    .push(space::horizontal())
                    .push(t(h, T_CAP, FG_3).font(MONO));
            }
            area(r.padding([5.0, SP2]), false, msg)
                .width(Length::Fill)
                .into()
        };
    let c = column![
        item("Open in browser", ICON_EXTERNAL, None, open_browser),
        item("Open here", ICON_EYE, Some(mod_hint), open_here),
        hline(),
        item("Copy link", ICON_COPY, None, copy_link),
    ]
    .spacing(1)
    .width(Length::Fixed(228.0));
    boxed(c, OVERLAY, LINE_2, R_L).padding(SP1).into()
}
