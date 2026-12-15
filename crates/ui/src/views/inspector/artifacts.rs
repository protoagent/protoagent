//! Artifacts tab: kind filter chips, the PR block and the other artifacts as rows.

use super::error::{error_block, tail_key};
use super::preview;
use super::prs::{pr_area, pr_section, reviewer};
use super::*;
use iced::widget::column;

/// Artifact kinds in filter order: (kind, icon, filter label). Unknown kinds go last.
const ART_KINDS: [(&str, &str, &str); 5] = [
    ("pr", "⌥", "Pull requests"),
    ("issue", "◎", "Issues"),
    ("link", "↗", "Links"),
    ("file", "▤", "Files"),
    ("todo", "□", "TODO"),
];

pub(super) fn kind_rank(k: &str) -> usize {
    ART_KINDS
        .iter()
        .position(|(n, ..)| *n == k)
        .unwrap_or(usize::MAX)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn artifacts<'a>(
    app: &'a App,
    p: &'a ProjectState,
    a: &'a Assignment,
    state: SessionState,
    why: &str,
    prs: &[Pr<'a>],
    others: &[&'a UiArtifact],
    open_term: Msg,
) -> El<'a> {
    // kinds present, in ART_KINDS order, then the rest by name
    let mut kinds: Vec<&str> = others.iter().map(|x| x.kind.as_str()).collect();
    if !prs.is_empty() {
        kinds.push("pr");
    }
    kinds.sort_by_key(|k| (kind_rank(k), *k));
    kinds.dedup();
    // a filter for a kind this session doesn't have shows everything
    let filter = app.insp.art_filter.as_deref().filter(|f| kinds.contains(f));
    let show = |k: &str| filter.is_none_or(|f| f == k);

    let mut col = column![].spacing(SP2);
    // a remote session: where it runs is the first artifact (FLEET-DESIGN decision 5)
    let node = &p.key().node;
    if !node.is_local() {
        // a live node needs no word; its latency is in Resources
        let state = match app.fl.fleet.get(node) {
            None => Some("removed"),
            Some(v) => (!v.live()).then(|| v.state.word()),
        };
        let wd = if a.worktree.is_empty() {
            a.cwd()
        } else {
            &a.worktree
        };
        let glyph = crate::views::fleet::node_glyph(app, node, theme::ICON_BTN_S, FG_2);
        col = col.push(boxed_list(vec![list_row(
            glyph.unwrap_or_else(|| t("⌂", T_BODY, FG_2).into()),
            row![
                t("Runs on", T_BODY, FG),
                t(app.node_host(node), T_BODY, FG).font(MONO)
            ]
            .spacing(SP_S)
            .into(),
            Some(
                row![]
                    .push(state.map(|s| t(s, T_META, FG_3)))
                    .push(fit(wd.to_string(), T_META, FG_3, MONO))
                    .spacing(SP2)
                    .into(),
            ),
            t("›", T_BODY, FG_3).into(),
            Msg::Fleet(crate::FleetMsg::Open(node.clone())),
        )]));
    }
    if kinds.len() > 1 {
        let mut chips = row![chip(
            "All",
            Some(prs.len() + others.len()),
            filter.is_none(),
            Msg::View(ViewMsg::ArtFilter(None))
        )]
        .spacing(SP1);
        for k in &kinds {
            let n = if *k == "pr" {
                prs.len()
            } else {
                others.iter().filter(|x| x.kind == *k).count()
            };
            let name = ART_KINDS
                .iter()
                .find(|(n, ..)| n == k)
                .map_or(*k, |(.., l)| *l);
            chips = chips.push(chip(
                name,
                Some(n),
                filter == Some(*k),
                Msg::View(ViewMsg::ArtFilter(Some(k.to_string()))),
            ));
        }
        col = col.push(chips.wrap());
    }
    if state == SessionState::Error {
        let lines = if app.insp.tail.0 == tail_key(p, a) {
            app.insp.tail.1.clone()
        } else {
            Vec::new()
        };
        let name = session_label(p, a).0;
        col = col.push(error_block(
            &p.key(),
            &p.profiles,
            a,
            name,
            why.to_string(),
            lines,
            open_term,
        ));
    }
    if show("pr") {
        let summary = github::summarize(&prs.iter().map(|x| x.class).collect::<Vec<_>>());
        col = col.push(if summary.reviewer {
            reviewer(app, &p.key().node, prs, &summary.needs_action)
        } else {
            pr_area(app, p, a, prs, &summary.needs_action)
        });
    }
    if show("pr") {
        // PRs the session only looked at, and closed ones (no group of their own)
        let viewed = |x: &&Pr| x.class.relation == Relation::Viewed;
        let list: Vec<&Pr> = prs.iter().filter(viewed).collect();
        let session = p.key().session(&a.id);
        col = pr_section(app, col, "Viewed", &list, &session);
        let closed =
            |x: &&Pr| x.class.relation == Relation::Authored && x.class.group == Group::Closed;
        let list: Vec<&Pr> = prs.iter().filter(closed).collect();
        col = pr_section(app, col, "Closed", &list, &session);
    }
    let node = &p.key().node;
    let project = p.key().path.clone();
    for x in others.iter().filter(|x| show(&x.kind)) {
        col = col.push(art_row(app, node, x, &project));
    }
    // the PR block already names the problem when there is nothing else to show
    let gh = app.gh(node);
    if gh.problem.is_none() || prs.is_empty() {
        return col.into();
    }
    col.push(t(gh.status_line(), T_META, FG_3)).into()
}

/// A non-PR artifact (or a PR / issue that is not a session PR) as a row.
fn art_row<'a>(app: &'a App, node: &crate::NodeId, x: &'a UiArtifact, project: &str) -> El<'a> {
    let icon = ART_KINDS
        .iter()
        .find(|(k, ..)| *k == x.kind)
        .map_or("◇", |(_, i, _)| *i);
    if let Some(r) = github::short_ref(&x.url) {
        let st = app.gh_status(node, &x.url);
        if let Some(v) = st.flatten().and_then(adapt::issue_view) {
            return issue_row(&v, Msg::Window(WindowMsg::OpenUrl(x.url.clone())));
        }
        let sub = match st {
            Some(Some(st)) => st.title.clone(),
            Some(None) if app.gh_missing(node, &x.url) => {
                format!("no access for @{}", app.gh(node).login())
            }
            Some(None) => "status unavailable".into(),
            None => match &app.gh(node).problem {
                Some(p) => format!("no status: {p}"),
                None => "loading…".into(),
            },
        };
        return link_row(icon, r, Some(sub), &x.url);
    }
    if let Some(id) = protoagent_core::linear::issue_id(&x.url) {
        let open = Msg::Window(WindowMsg::OpenUrl(x.url.clone()));
        let sub = match app.node(node).linear.entries.get(&x.url) {
            Some(e) => match &e.issue {
                Some(i) => return linear_row(&adapt::linear_view(i), open),
                None => e.error.clone(),
            },
            None => "loading…".into(),
        };
        return link_row(icon, id.to_string(), Some(sub), &x.url);
    }
    if let Some(pv) = preview::describe(&x.url, project) {
        let fav = crate::app::favicon_host(&x.url).and_then(|h| app.favicons.get(h)?.as_ref());
        return preview::row(&pv, fav, &x.url, node);
    }
    list_row(
        t(icon, T_BODY, FG_2).into(),
        fit(x.text.clone(), T_BODY, FG, SANS),
        None,
        space::horizontal().width(0).into(),
        Msg::Noop,
    )
}
