//! Inspector (B4, docs/ui/mockup/b4.html `#insp`): the selected session's header, then
//! Artifacts (PR summary and groups, or the reviewer layout), Resources and Activity.
//! Used next to the Sessions table and, by Ctrl I, next to the terminal.

use super::*;

mod activity;
mod artifacts;
pub(super) mod error;
mod preview;
pub(super) mod prs;
pub(super) mod resources;

use crate::data::{ProfileInfo, SessionState, UiArtifact};
use iced::widget::column;
use iced::Task;
use protoagent_core::github::{self, Class, Group, Relation, Status};
use protoagent_ui_lib::components::*;
use protoagent_ui_lib::model::PrState;
use protoagent_ui_lib::theme::*;

use activity::activity;
use artifacts::{artifacts, kind_rank};
use resources::resources;

pub(super) fn inspector(app: &App) -> El<'_> {
    let body: El = match app.inspected() {
        Some((p, a)) => session(app, p, a),
        None => container(state_block(Block::Empty {
            title: "No session selected".into(),
            why: "Pick a session to see its pull requests, resources and events.".into(),
            action: None,
        }))
        .padding(SP3)
        .into(),
    };
    container(body)
        .width(app.layout.insp_w)
        .height(Length::Fill)
        .into()
}

/// A session PR with its classification.
struct Pr<'a> {
    st: &'a Status,
    class: Class,
}

fn node_badge<'a>(app: &'a App, node: &crate::NodeId) -> Option<El<'a>> {
    if node.is_local() {
        return None;
    }
    let glyph = crate::views::fleet::node_glyph(app, node, ICON_BTN_S, FG_2)
        .unwrap_or_else(|| t("⌂", ICON_BTN_S, FG_2).into());
    let btn: El = iced::widget::button(container(glyph).center(ICON_M))
        .padding(0)
        .style(|_, s| {
            let hot = matches!(
                s,
                iced::widget::button::Status::Hovered | iced::widget::button::Status::Pressed
            );
            iced::widget::button::Style {
                background: Some(iced::Background::Color(if hot { OVERLAY } else { BTN_BG })),
                text_color: FG_2,
                border: edge(
                    if hot {
                        LINE_2
                    } else {
                        iced::Color::TRANSPARENT
                    },
                    R_S,
                ),
                ..Default::default()
            }
        })
        .on_press(Msg::Fleet(crate::FleetMsg::Open(node.clone())))
        .into();
    Some(super::fleet::node_tooltip(
        app,
        node,
        btn,
        iced::widget::tooltip::Position::Left,
    ))
}

fn head_right_widget<'a>(app: &'a App, node: &crate::NodeId, agent: &str) -> El<'a> {
    let agent_emblem = ag(agent);
    match node_badge(app, node) {
        Some(nb) => column![agent_emblem, nb]
            .spacing(SP1)
            .align_x(Alignment::Center)
            .into(),
        None => agent_emblem,
    }
}

fn session<'a>(app: &'a App, p: &'a ProjectState, a: &'a Assignment) -> El<'a> {
    let info = p.info_of(&a.id);
    let state = p.dot_status(a);
    let node = &p.key().node;
    let prs: Vec<Pr> = app
        .session_prs(node, a)
        .into_iter()
        .map(|st| Pr {
            st,
            class: app.pr_class(node, a, st),
        })
        .collect();
    // the row's "why" names the session's own open PR (`App::own_pr`, from `prs` above)
    let own_pr = prs
        .iter()
        .find(|x| {
            x.class.relation == github::Relation::Authored
                && !matches!(x.class.group, github::Group::Merged | github::Group::Closed)
        })
        .and_then(|x| adapt::pr_view(x.st));
    let v = adapt::session_view(a, info, state, Some(p), own_pr.as_ref());
    let open_term = || {
        Msg::Session(SessionMsg::OpenTerminal {
            project: p.key(),
            session: p.key().session(&a.id),
        })
    };

    let arts: Vec<&UiArtifact> = p.artifacts_of(&a.id).collect();
    // PR artifacts are counted through `prs`; the rest are plain rows
    let mut others: Vec<&UiArtifact> = arts
        .iter()
        .copied()
        // an `/issues/N` link of a PR is the same card
        .filter(|x| {
            let url = x.url.replacen("/issues/", "/pull/", 1);
            !prs.iter().any(|p| p.st.url == url)
        })
        // no proof and GitHub has no such PR: a quote; with proof it is a repo we can't see
        .filter(|x| x.proven || !app.gh_missing(node, &x.url))
        .collect();
    // as in the mockup: links under the PRs, not mixed by age
    others.sort_by_key(|x| kind_rank(&x.kind));
    let n_arts = prs.len() + others.len();
    let tab_of = |label: &str, n: Option<usize>, k: InspectorTab| {
        tab(
            label,
            n,
            app.insp.tab == k,
            Msg::View(ViewMsg::InspectorTab(k)),
        )
    };
    let tabs = column![
        row![
            tab_of("Artifacts", Some(n_arts), InspectorTab::Artifacts),
            tab_of("Resources", None, InspectorTab::Resources),
            tab_of("Activity", None, InspectorTab::Activity),
        ]
        .padding([0.0, SP2]),
        hline()
    ];
    let pane: El = match app.insp.tab {
        InspectorTab::Artifacts => artifacts(app, p, a, state, &v.why, &prs, &others, open_term()),
        InspectorTab::Resources => {
            // a remote session: the round trip to its node
            let node = &p.key().node;
            let latency = (!node.is_local())
                .then(|| app.fl.fleet.get(node))
                .flatten()
                .filter(|v| v.live())
                .map(|v| v.latency_ms);
            resources(p, a, latency)
        }
        InspectorTab::Activity => activity(app, &p.key().session(&a.id)),
    };
    // the summary takes the header's place: the row in the table and the rail already name the
    // session and its state
    let top: El = match p.summaries.get(&a.id).filter(|_| app.prefs.summaries) {
        Some(s) => summary(&s.text, node_badge(app, node)),
        None => container(session_row(
            &v,
            Var::Header,
            RowCtx {
                on: false,
                num: None,
                show_num: false,
                end: None,
                right: Some(head_right_widget(app, node, &a.agent)),
                project: &p.info.name,
                press: Msg::Noop,
                action: Msg::Noop,
                terminal: open_term(),
            },
        ))
        .padding([SP2, SP4])
        .into(),
    };
    column![top, hline(), tabs, scroll(container(pane).padding(SP3))].into()
}

/// Lines of a session summary before it is clipped (`ui/SYSTEM.md` §4, inspector).
const SUMMARY_LINES: f32 = 4.0;

/// A session summary in the header's place, wrapped.
fn summary<'a>(text: &str, corner: Option<El<'a>>) -> El<'a> {
    let body = t(text.to_string(), T_META, FG_2).wrapping(iced::widget::text::Wrapping::Word);
    let clipped = container(body)
        .width(Length::Fill)
        .max_height((T_META * 1.38 * SUMMARY_LINES).ceil())
        .clip(true);
    let content: El = match corner {
        Some(c) => row![clipped, c]
            .spacing(SP2)
            .align_y(Alignment::Start)
            .into(),
        None => clipped.into(),
    };
    container(content).padding([SP3, SP4]).into()
}

fn link_row<'a>(icon: &str, title: String, sub: Option<String>, url: &str) -> El<'a> {
    list_row(
        t(icon.to_string(), T_BODY, FG_2).into(),
        fit(title, T_BODY, FG, SANS),
        sub.map(|s| fit(s, T_META, FG_3, MONO)),
        space::horizontal().width(0).into(),
        if url.is_empty() {
            Msg::Noop
        } else {
            Msg::Window(WindowMsg::OpenUrl(url.to_string()))
        },
    )
}

/// "Review required" → "review required"; "CI failing" stays.
pub(super) fn first_lower(s: &str) -> String {
    if s.starts_with("CI") {
        return s.to_string();
    }
    let mut c = s.chars();
    c.next()
        .map_or(String::new(), |f| f.to_lowercase().chain(c).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_lower_keeps_ci() {
        assert_eq!(first_lower("Review required"), "review required");
        assert_eq!(first_lower("CI failing"), "CI failing");
        assert_eq!(first_lower(""), "");
    }
}
