//! PrRow: GitHub's list item, in GitHub's palette and words (SYSTEM.md §1a), and octicons.

use super::primitives::{area, avatar, boxed, btn, hline, surface, Kind};
use super::text::{fit, t};
use crate::model::PrState;
use crate::theme::{
    CANVAS, FG, FG_2, FG_3, GH_CLOSED, GH_DRAFT, GH_MERGED, GH_OPEN, GH_PENDING, ICON_L, ICON_M,
    ICON_S, LINE, LINE_2, MONO, NEG, POS, RAISED, R_M, SANS, SANS_SEMI, SP1, SP2, SP3, SP4, SP_S,
    T_BODY, T_CAP, T_META,
};
use iced::widget::{column, container, row, space, svg};
use iced::{Alignment, Background, Color, Element, Length, Padding};

// ── octicons ──

/// Octicon path data, 16 px viewBox. From github.com/primer/octicons, MIT licence,
/// Copyright (c) GitHub Inc.
pub fn oct_path(name: &str) -> &'static str {
    match name {
        "pr" => "M1.5 3.25a2.25 2.25 0 1 1 3 2.122v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.25 2.25 0 0 1 1.5 3.25Zm5.677-.177L9.573.677A.25.25 0 0 1 10 .854V2.5h1A2.5 2.5 0 0 1 13.5 5v5.628a2.251 2.251 0 1 1-1.5 0V5a1 1 0 0 0-1-1h-1v1.646a.25.25 0 0 1-.427.177L7.177 3.427a.25.25 0 0 1 0-.354ZM3.75 2.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm0 9.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm8.25.75a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0Z",
        "merged" => "M5.45 5.154A4.25 4.25 0 0 0 9.25 7.5h1.378a2.251 2.251 0 1 1 0 1.5H9.25A5.734 5.734 0 0 1 5 7.123v3.505a2.25 2.25 0 1 1-1.5 0V5.372a2.25 2.25 0 1 1 1.95-.218ZM4.25 13.5a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Zm8.5-4.5a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5ZM5 3.25a.75.75 0 1 0 0 .005V3.25Z",
        "draft" => "M3.25 1A2.25 2.25 0 0 1 4 5.372v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.251 2.251 0 0 1 3.25 1Zm9.5 14a2.25 2.25 0 1 1 0-4.5 2.25 2.25 0 0 1 0 4.5ZM2.5 3.25a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0ZM3.25 12a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm9.5 0a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5ZM14 7.5a1.25 1.25 0 1 1-2.5 0 1.25 1.25 0 0 1 2.5 0Zm0-4.25a1.25 1.25 0 1 1-2.5 0 1.25 1.25 0 0 1 2.5 0Z",
        "pr-closed" => "M3.25 1A2.25 2.25 0 0 1 4 5.372v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.251 2.251 0 0 1 3.25 1Zm9.5 5.5a.75.75 0 0 1 .75.75v3.378a2.251 2.251 0 1 1-1.5 0V7.25a.75.75 0 0 1 .75-.75Zm-2.03-5.273a.75.75 0 0 1 1.06 0l.97.97.97-.97a.748.748 0 0 1 1.265.332.75.75 0 0 1-.205.729l-.97.97.97.97a.751.751 0 0 1-.018 1.042.751.751 0 0 1-1.042.018l-.97-.97-.97.97a.749.749 0 0 1-1.275-.326.749.749 0 0 1 .215-.734l.97-.97-.97-.97a.75.75 0 0 1 0-1.06ZM2.5 3.25a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0ZM3.25 12a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm9.5 0a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Z",
        "check" => "M13.78 4.22a.75.75 0 0 1 0 1.06l-7.25 7.25a.75.75 0 0 1-1.06 0L2.22 9.28a.751.751 0 0 1 .018-1.042.751.751 0 0 1 1.042-.018L6 10.94l6.72-6.72a.75.75 0 0 1 1.06 0Z",
        "x" => "M3.72 3.72a.75.75 0 0 1 1.06 0L8 6.94l3.22-3.22a.749.749 0 0 1 1.275.326.749.749 0 0 1-.215.734L9.06 8l3.22 3.22a.749.749 0 0 1-.326 1.275.749.749 0 0 1-.734-.215L8 9.06l-3.22 3.22a.751.751 0 0 1-1.042-.018.751.751 0 0 1-.018-1.042L6.94 8 3.72 4.78a.75.75 0 0 1 0-1.06Z",
        "diff" => "M1 1.75C1 .784 1.784 0 2.75 0h7.586c.464 0 .909.184 1.237.513l2.914 2.914c.329.328.513.773.513 1.237v9.586A1.75 1.75 0 0 1 13.25 16H2.75A1.75 1.75 0 0 1 1 14.25Zm1.75-.25a.25.25 0 0 0-.25.25v12.5c0 .138.112.25.25.25h10.5a.25.25 0 0 0 .25-.25V4.664a.25.25 0 0 0-.073-.177l-2.914-2.914a.25.25 0 0 0-.177-.073ZM8 3.25a.75.75 0 0 1 .75.75v1.5h1.5a.75.75 0 0 1 0 1.5h-1.5v1.5a.75.75 0 0 1-1.5 0V7h-1.5a.75.75 0 0 1 0-1.5h1.5V4A.75.75 0 0 1 8 3.25Zm-3 8a.75.75 0 0 1 .75-.75h4.5a.75.75 0 0 1 0 1.5h-4.5a.75.75 0 0 1-.75-.75Z",
        "comment" => "M1 2.75C1 1.784 1.784 1 2.75 1h10.5c.966 0 1.75.784 1.75 1.75v7.5A1.75 1.75 0 0 1 13.25 12H9.06l-2.573 2.573A1.458 1.458 0 0 1 4 13.543V12H2.75A1.75 1.75 0 0 1 1 10.25Zm1.75-.25a.25.25 0 0 0-.25.25v7.5c0 .138.112.25.25.25h2a.75.75 0 0 1 .75.75v2.19l2.72-2.72a.749.749 0 0 1 .53-.22h4.5a.25.25 0 0 0 .25-.25v-7.5a.25.25 0 0 0-.25-.25Z",
        "issue-opened" => "M8 9.5a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3Z M8 0a8 8 0 1 1 0 16A8 8 0 0 1 8 0ZM1.5 8a6.5 6.5 0 1 0 13 0 6.5 6.5 0 0 0-13 0Z",
        "issue-closed" => "M11.28 6.78a.75.75 0 0 0-1.06-1.06L7.25 8.69 5.78 7.22a.75.75 0 0 0-1.06 1.06l2 2a.75.75 0 0 0 1.06 0l3.5-3.5Z M16 8A8 8 0 1 1 0 8a8 8 0 0 1 16 0Zm-1.5 0a6.5 6.5 0 1 0-13 0 6.5 6.5 0 0 0 13 0Z",
        "skip" => "M8 0a8 8 0 1 1 0 16A8 8 0 0 1 8 0ZM1.5 8a6.5 6.5 0 1 0 13 0 6.5 6.5 0 0 0-13 0Zm9.78-2.22-5.5 5.5a.749.749 0 0 1-1.275-.326.749.749 0 0 1 .215-.734l5.5-5.5a.751.751 0 0 1 1.042.018.751.751 0 0 1 .018 1.042Z",
        "person" => "M10.561 8.073a6.005 6.005 0 0 1 3.432 5.142.75.75 0 1 1-1.498.07 4.5 4.5 0 0 0-8.99 0 .75.75 0 0 1-1.498-.07 6.004 6.004 0 0 1 3.431-5.142 3.999 3.999 0 1 1 5.123 0ZM10.5 5a2.5 2.5 0 1 0-5 0 2.5 2.5 0 0 0 5 0Z",
        "sync" => "M1.705 8.005a.75.75 0 0 1 .834.656 5.5 5.5 0 0 0 9.592 2.97l-1.204-1.204a.25.25 0 0 1 .177-.427h3.646a.25.25 0 0 1 .25.25v3.646a.25.25 0 0 1-.427.177l-1.38-1.38A7.002 7.002 0 0 1 1.05 8.84a.75.75 0 0 1 .656-.834ZM8 2.5a5.487 5.487 0 0 0-4.131 1.869l1.204 1.204A.25.25 0 0 1 4.896 6H1.25A.25.25 0 0 1 1 5.75V2.104a.25.25 0 0 1 .427-.177l1.38 1.38A7.002 7.002 0 0 1 14.95 7.16a.75.75 0 0 1-1.49.178A5.5 5.5 0 0 0 8 2.5Z",
        "paperclip" => "M12.212 3.02a1.753 1.753 0 0 0-2.478.003l-5.83 5.83a3.007 3.007 0 0 0-.88 2.127c0 .795.315 1.551.88 2.116.567.567 1.333.89 2.126.89.79 0 1.548-.321 2.116-.89l5.48-5.48a.75.75 0 0 1 1.061 1.06l-5.48 5.48a4.492 4.492 0 0 1-3.177 1.33c-1.2 0-2.345-.487-3.187-1.33a4.483 4.483 0 0 1-1.32-3.177c0-1.195.475-2.341 1.32-3.186l5.83-5.83a3.25 3.25 0 0 1 5.553 2.297c0 .863-.343 1.691-.953 2.301L7.439 12.39c-.375.377-.884.59-1.416.593a1.998 1.998 0 0 1-1.412-.593 1.992 1.992 0 0 1 0-2.828l5.48-5.48a.751.751 0 0 1 1.042.018.751.751 0 0 1 .018 1.042l-5.48 5.48a.492.492 0 0 0 0 .707.499.499 0 0 0 .352.154.51.51 0 0 0 .356-.154l5.833-5.827a1.755 1.755 0 0 0 0-2.481Z",
        "issue-tracks" => "M1.5 8a6.5 6.5 0 0 1 13 0A.75.75 0 0 0 16 8a8 8 0 1 0-8 8 .75.75 0 0 0 0-1.5A6.5 6.5 0 0 1 1.5 8Z M8 9.5a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3Zm1.5 1.75a.75.75 0 0 1 .75-.75h5a.75.75 0 0 1 0 1.5h-5a.75.75 0 0 1-.75-.75Zm2.75 2.25a.75.75 0 0 0 0 1.5h3a.75.75 0 0 0 0-1.5h-3Z",
        "commit" => "M11.93 8.5a4.002 4.002 0 0 1-7.86 0H.75a.75.75 0 0 1 0-1.5h3.32a4.002 4.002 0 0 1 7.86 0h3.32a.75.75 0 0 1 0 1.5Zm-1.43-.75a2.5 2.5 0 1 0-5 0 2.5 2.5 0 0 0 5 0Z",
        _ => "",
    }
}

/// An octicon (or "dot") tinted with `color`. The SVG is built once per name and cached by
/// iced's handle id.
pub fn oi<'a, M: 'a>(name: &'static str, color: Color, size: f32) -> Element<'a, M> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<&'static str, svg::Handle>>> = OnceLock::new();
    let h = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(name)
        .or_insert_with(|| {
            let body = if name == "dot" {
                r#"<circle cx="8" cy="8" r="4"/>"#.to_string()
            } else {
                format!(r#"<path d="{}"/>"#, oct_path(name))
            };
            svg::Handle::from_memory(
                format!(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="#fff">{body}</svg>"##)
                    .into_bytes(),
            )
        })
        .clone();
    svg(h)
        .width(size)
        .height(size)
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

// ── PrRow ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ci {
    None,
    Ok,
    Fail,
    Run,
}

/// What a PR row shows. The app maps GitHub statuses into it, the gallery its fixtures.
#[derive(Debug, Clone)]
pub struct PrView {
    pub number: u32,
    pub title: String,
    /// review state; never `CiFailing`, `ci` decides that
    pub review: PrState,
    pub ci: Ci,
    pub add: u32,
    pub del: u32,
    /// since the last update: "6m", "2d", "now", "—" when unknown
    pub age: String,
    /// who opened it (the user, for their own sessions)
    pub author: String,
    /// reviewer whose avatar shows on the right; empty = none
    pub reviewer: String,
    pub comments: u32,
    /// closed without merging: the row shows the closed icon and no review state
    pub closed: bool,
}

impl PrView {
    /// state as the row shows it: CI failing outranks the review state, not a draft or a
    /// merged PR (as `github::classify`)
    pub fn state(&self) -> PrState {
        match (self.review, self.ci) {
            (s @ (PrState::Merged | PrState::Draft), _) => s,
            (_, Ci::Fail) => PrState::CiFailing,
            (s, _) => s,
        }
    }
}

/// A `data::ago` age as a phrase: "5m ago", "now"; empty when the time is unknown.
pub fn ago_phrase(age: &str) -> String {
    match age {
        "" | "—" => String::new(),
        "now" => "now".into(),
        a => format!("{a} ago"),
    }
}

/// The row's meta line. `age` dates the last update, not the opening or the merge.
fn meta_text(p: &PrView, narrow: bool, has_review: bool) -> String {
    let when = ago_phrase(&p.age);
    if narrow {
        let state = match p.review {
            _ if p.closed => " · closed",
            PrState::Merged => " · merged",
            _ if has_review => "",
            _ => " · open",
        };
        return format!("#{}{state} {when}", p.number)
            .trim_end()
            .to_string();
    }
    let who = match p.review {
        _ if p.closed => format!(" by {} · closed", p.author),
        PrState::Merged => format!(" by {} · merged", p.author),
        _ => format!(" by {}", p.author),
    };
    if when.is_empty() {
        format!("#{}{who}", p.number)
    } else {
        format!("#{}{who} · updated {when}", p.number)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PrOpt {
    /// inspector: the author is always you, the review state goes first
    pub narrow: bool,
    pub diff: bool,
    /// keyboard cursor is on this row
    pub selected: bool,
    /// the action button is unavailable (Merge without `mergeable: MERGEABLE`)
    pub action_off: bool,
    /// not our PR: no action button
    pub no_action: bool,
}

pub fn pr_icon<'a, M: 'a>(review: PrState) -> Element<'a, M> {
    match review {
        PrState::Merged => oi("merged", GH_MERGED, ICON_L),
        PrState::Draft => oi("draft", GH_DRAFT, ICON_L),
        _ => oi("pr", GH_OPEN, ICON_L),
    }
}

fn ci_icon<'a, M: 'a>(ci: Ci) -> Option<Element<'a, M>> {
    match ci {
        Ci::Ok => Some(oi("check", GH_OPEN, ICON_M)),
        Ci::Fail => Some(oi("x", GH_CLOSED, ICON_M)),
        Ci::Run => Some(oi("dot", GH_PENDING, ICON_M)),
        Ci::None => None,
    }
}

/// review state in GitHub's words, with its icon
fn review<'a, M: 'a>(s: PrState) -> Option<Element<'a, M>> {
    let (ic, tx, c) = match s {
        PrState::Approved => (Some("check"), "Approved", GH_OPEN),
        PrState::ChangesRequested => (Some("diff"), "Changes requested", GH_CLOSED),
        PrState::ReviewRequired => (None, "Review required", FG_3),
        PrState::Draft => (None, "Draft", FG_3),
        _ => return None,
    };
    let mut r = row![].spacing(SP1).align_y(Alignment::Center);
    if let Some(ic) = ic {
        r = r.push(oi(ic, c, ICON_S));
    }
    Some(r.push(t(tx, T_META, c)).into())
}

fn comments<'a, M: 'a>(n: u32) -> Element<'a, M> {
    counter("comment", n.to_string())
}

/// A muted octicon and its number: the counters on the right of a row.
fn counter<'a, M: 'a>(icon: &'static str, n: String) -> Element<'a, M> {
    row![oi(icon, FG_3, ICON_M), t(n, T_META, FG_3)]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .into()
}

// ── IssueRow ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueState {
    Open,
    /// closed as completed
    Done,
    /// closed as not planned or duplicate
    NotPlanned,
}

/// What an issue row shows.
#[derive(Debug, Clone)]
pub struct IssueView {
    pub number: u32,
    pub title: String,
    pub state: IssueState,
    pub author: String,
    /// `data::ago` of the last update
    pub age: String,
    pub comments: u32,
}

/// "#197 · @mike · 2d ago"; parts that are unknown are left out.
pub fn issue_meta(v: &IssueView) -> String {
    let mut parts = vec![format!("#{}", v.number)];
    if !v.author.is_empty() {
        parts.push(format!("@{}", v.author));
    }
    let when = ago_phrase(&v.age);
    if !when.is_empty() {
        parts.push(when);
    }
    parts.join(" · ")
}

/// An issue as a list row, with GitHub's state icon and comment count.
pub fn issue_row<'a, M: Clone + 'a>(v: &IssueView, press: M) -> Element<'a, M> {
    let icon = match v.state {
        IssueState::Open => oi("issue-opened", GH_OPEN, ICON_L),
        IssueState::Done => oi("issue-closed", GH_MERGED, ICON_L),
        IssueState::NotPlanned => oi("skip", GH_DRAFT, ICON_L),
    };
    let right = match v.comments {
        0 => space::horizontal().width(0).into(),
        n => comments(n),
    };
    super::blocks::list_row(
        icon,
        fit(v.title.clone(), T_BODY, FG, SANS),
        Some(fit(issue_meta(v), T_META, FG_3, MONO)),
        right,
        press,
    )
}

// ── LinearRow ──

/// What a Linear issue row shows (`core::linear::Issue`).
#[derive(Debug, Clone)]
pub struct LinearView {
    /// "CAN-3361"
    pub identifier: String,
    pub title: String,
    /// workflow state name: "In Progress"
    pub state: String,
    /// triage | backlog | unstarted | started | completed | canceled
    pub state_type: String,
    pub comments: u32,
    pub children: u32,
    pub children_done: u32,
    pub attachments: u32,
}

const LIN_BACKLOG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="8.5" stroke="#9198a1" stroke-width="2.0" stroke-dasharray="3 3"/></svg>"##;
const LIN_TODO: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="8.5" stroke="#9198a1" stroke-width="2.0"/></svg>"##;
const LIN_STARTED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="8.5" fill="#d29922" fill-opacity="0.16" stroke="#d29922" stroke-width="2.0"/><path d="M12 6a6 6 0 0 1 0 12Z" fill="#d29922"/></svg>"##;
const LIN_DONE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="8.8" fill="#ab7df8" fill-opacity="0.20" stroke="#ab7df8" stroke-opacity="0.85" stroke-width="1.8"/><path d="m8.4 12.2 2.4 2.4 4.8-5.0" stroke="#ab7df8" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;
const LIN_CANCELED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="8.5" stroke="#9198a1" stroke-opacity="0.7" stroke-width="1.8"/><path d="m9 9 6 6M15 9l-6 6" stroke="#9198a1" stroke-opacity="0.8" stroke-width="1.9" stroke-linecap="round"/></svg>"##;

fn linear_svg<'a, M: 'a>(state_type: &str) -> Element<'a, M> {
    let src = match state_type {
        "started" => LIN_STARTED,
        "completed" => LIN_DONE,
        "canceled" => LIN_CANCELED,
        "backlog" | "triage" => LIN_BACKLOG,
        _ => LIN_TODO,
    };
    iced::widget::svg(iced::widget::svg::Handle::from_memory(src.as_bytes()))
        .width(17.0)
        .height(17.0)
        .style(|_, _| iced::widget::svg::Style { color: None })
        .into()
}

fn counter_s<'a, M: 'a>(name: &'static str, text: String) -> Element<'a, M> {
    row![oi(name, FG_3, 13.0), t(text, T_CAP, FG_3)]
        .spacing(3)
        .align_y(Alignment::Center)
        .into()
}

/// A Linear issue as a list row: bespoke Linear status SVG, title, then "CAN-3361 In Progress"
/// (MONO id + SANS state) with compact sub-issue, attachment and comment counters.
pub fn linear_row<'a, M: Clone + 'a>(v: &LinearView, press: M) -> Element<'a, M> {
    let icon = linear_svg(&v.state_type);
    let mut sub = row![t(v.identifier.clone(), T_CAP, FG_3).font(MONO)]
        .spacing(SP_S)
        .align_y(Alignment::Center);
    if !v.state.is_empty() {
        sub = sub.push(t(v.state.clone(), T_CAP, FG_2));
    }
    if v.children > 0 {
        sub = sub.push(counter_s(
            "issue-tracks",
            format!("{}/{}", v.children_done, v.children),
        ));
    }
    if v.attachments > 0 {
        sub = sub.push(counter_s("paperclip", v.attachments.to_string()));
    }
    if v.comments > 0 {
        sub = sub.push(counter_s("comment", v.comments.to_string()));
    }
    super::blocks::list_row(
        icon,
        fit(v.title.clone(), T_BODY, FG, SANS),
        Some(sub.wrap().into()),
        space::horizontal().width(0).into(),
        press,
    )
}

/// `press`: click on the row; `action`: the state's action button (`PrState::action`).
pub fn pr_row<'a, M: Clone + 'a>(p: &PrView, o: PrOpt, press: M, action: M) -> Element<'a, M> {
    let mut title = row![fit(p.title.clone(), T_BODY, FG, SANS_SEMI)]
        .spacing(6)
        .align_y(Alignment::Center);
    if let Some(ci) = ci_icon(p.ci) {
        title = title.push(ci);
    }
    let rv = if p.closed {
        None
    } else {
        review::<M>(p.review)
    };
    let has_review = rv.is_some();
    let meta_txt = meta_text(p, o.narrow, has_review);
    let mut meta = row![].spacing(SP2).align_y(Alignment::Center);
    if o.narrow {
        // whole tokens, each its own wrap unit: the number never goes past the edge (F-04)
        if let Some(r) = rv {
            meta = meta.push(row![r, t("·", T_META, FG_3)].spacing(SP1));
        }
        meta = meta.push(t(meta_txt, T_META, FG_3));
        if !p.author.is_empty() {
            meta = meta.push(t(p.author.clone(), T_META, FG_3));
        }
        meta = meta.push(
            row![
                t(format!("+{}", p.add), T_META, POS),
                t(format!("−{}", p.del), T_META, NEG)
            ]
            .spacing(SP1),
        );
        if p.comments > 0 {
            meta = meta.push(comments(p.comments));
        }
        if !p.reviewer.is_empty() {
            meta = meta.push(avatar(&p.reviewer));
        }
    } else {
        // whole wrap units without leading separators so wrapped lines start cleanly
        meta = meta.push(t(meta_txt, T_META, FG_3));
        if let Some(r) = rv {
            meta = meta.push(r);
        }
        if o.diff {
            meta = meta.push(
                row![
                    t(format!("+{}", p.add), T_META, POS),
                    t(format!("−{}", p.del), T_META, NEG)
                ]
                .spacing(SP1),
            );
        }
    }
    let mut right = row![].spacing(SP3).align_y(Alignment::Center);
    if p.comments > 0 && !o.narrow {
        right = right.push(comments(p.comments));
    }
    if !p.reviewer.is_empty() && !o.narrow {
        right = right.push(avatar(&p.reviewer));
    }
    if let Some((a, _)) = p.state().action().filter(|_| !o.no_action && !p.closed) {
        let b = btn(a, Kind::Normal, true, None, action);
        right = right.push(if o.action_off {
            b.on_press_maybe(None)
        } else {
            b
        });
    }
    let icon = if p.closed {
        oi("pr-closed", GH_CLOSED, ICON_L)
    } else {
        pr_icon(p.review)
    };
    let icon = container(icon).padding(Padding {
        top: 1.0,
        ..Padding::ZERO
    });
    let r = if o.narrow {
        // the action shares the title's line: the meta gets the whole width
        let body = column![title.push(right), meta.wrap().vertical_spacing(2),]
            .spacing(2)
            .width(Length::Fill);
        row![icon, body]
    } else {
        let body = column![title, meta.wrap().vertical_spacing(2)]
            .spacing(2)
            .width(Length::Fill);
        row![icon, body, right]
    };
    let r = r.spacing(SP2).align_y(Alignment::Start).padding([SP2, SP3]);
    area(r, o.selected, press).width(Length::Fill).into()
}

/// GitHub's bordered list: rows split by lines, optional header strip
pub fn gh_box<'a, M: 'a>(
    head: Option<Element<'a, M>>,
    rows: Vec<Element<'a, M>>,
) -> Element<'a, M> {
    let mut col = column![];
    let has_head = head.is_some();
    if let Some(h) = head {
        col = col.push(
            container(h)
                .padding([SP3, SP4])
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(RAISED)),
                    ..Default::default()
                }),
        );
    }
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 || has_head {
            col = col.push(hline());
        }
        col = col.push(r);
    }
    boxed(col, CANVAS, LINE, R_M)
        .width(Length::Fill)
        .clip(true)
        .into()
}

// ── stack bar (inspector PR summary, `.pbar` / `.pb-*`) ──

fn pb_color(s: PrState) -> Color {
    match s {
        PrState::Merged => GH_MERGED,
        PrState::Approved => GH_OPEN,
        PrState::ReviewRequired => GH_DRAFT,
        PrState::Draft => LINE_2,
        PrState::CiFailing | PrState::ChangesRequested => GH_CLOSED,
    }
}

fn pb_seg<'a, M: 'a>(s: PrState, w: Length, h: f32) -> Element<'a, M> {
    let c = pb_color(s);
    container(space::horizontal())
        .width(w)
        .height(h)
        // iced has no hatching: changes-requested is an outlined segment instead
        .style(move |_| {
            if s == PrState::ChangesRequested {
                surface(Color { a: 0.35, ..c }, c, 2.0)
            } else {
                surface(c, c, 2.0)
            }
        })
        .into()
}

/// Stack bar of a PR set, `parts` = (state, count) in bar order: one segment per PR up to
/// 24 PRs, then one per state sized by its count.
pub fn pr_bar<'a, M: 'a>(parts: &[(PrState, usize)]) -> Element<'a, M> {
    let total: usize = parts.iter().map(|(_, n)| n).sum();
    let segs: Vec<Element<'a, M>> = if total <= 24 {
        parts
            .iter()
            .flat_map(|(k, n)| std::iter::repeat_n(*k, *n))
            .map(|k| pb_seg(k, Length::FillPortion(1), 8.0))
            .collect()
    } else {
        parts
            .iter()
            .map(|(k, n)| {
                pb_seg(
                    *k,
                    Length::FillPortion(u16::try_from(*n).unwrap_or(u16::MAX)),
                    8.0,
                )
            })
            .collect()
    };
    row(segs).spacing(2).into()
}

/// Legend entry of the stack bar: the state's swatch and "N label".
pub fn pr_legend<'a, M: 'a>(s: PrState, text: String) -> Element<'a, M> {
    row![pb_seg(s, Length::Fixed(8.0), 8.0), t(text, T_META, FG_2)]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
}

/// Our own review of someone else's PR (reviewer sessions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
    /// the author pushed after our review
    NewCommits,
}

impl Verdict {
    /// From GitHub's review state (APPROVED, CHANGES_REQUESTED, COMMENTED, …).
    pub fn from_review(state: &str) -> Verdict {
        match state {
            "APPROVED" => Verdict::Approved,
            "CHANGES_REQUESTED" => Verdict::ChangesRequested,
            _ => Verdict::Commented,
        }
    }
}

/// A verdict as GitHub shows it: octicon and text in the verdict's colour.
pub fn verdict<'a, M: 'a>(v: Verdict, text: String) -> Element<'a, M> {
    let (ic, c) = match v {
        Verdict::Approved => (Some("check"), GH_OPEN),
        Verdict::ChangesRequested => (Some("diff"), GH_CLOSED),
        Verdict::Commented => (Some("comment"), FG_2),
        Verdict::NewCommits => (None, GH_PENDING),
    };
    let mut r = row![].spacing(SP1).align_y(Alignment::Center);
    if let Some(ic) = ic {
        r = r.push(oi(ic, c, ICON_S));
    }
    r.push(t(text, T_META, c)).into()
}

/// Compact GitHub state pill for the PR Viewer header: octicon + state label in `GH_*` colour.
pub fn pr_state_badge<'a, M: 'a>(state: protoagent_core::github::State) -> Element<'a, M> {
    use protoagent_core::github::State;
    let (icon_name, label, c) = match state {
        State::Open => ("pr", "Open", GH_OPEN),
        State::Draft => ("draft", "Draft", GH_DRAFT),
        State::Merged => ("merged", "Merged", GH_MERGED),
        State::Closed => ("pr-closed", "Closed", GH_CLOSED),
    };
    container(
        row![
            oi(icon_name, c, ICON_S),
            t(label, T_META, c).font(SANS_SEMI)
        ]
        .spacing(SP1)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP2])
    .style(move |_| surface(Color { a: 0.14, ..c }, Color { a: 0.4, ..c }, R_M))
    .into()
}

/// Solid GitHub-style state pill (used in the PR Viewer header).
pub fn pr_state_badge_solid<'a, M: 'a>(state: protoagent_core::github::State) -> Element<'a, M> {
    use protoagent_core::github::State;
    let (icon_name, label, bg) = match state {
        State::Open => ("pr", "Open", GH_OPEN),
        State::Draft => ("draft", "Draft", GH_DRAFT),
        State::Merged => ("merged", "Merged", GH_MERGED),
        State::Closed => ("pr-closed", "Closed", GH_CLOSED),
    };
    let fg = CANVAS;
    container(
        row![
            oi(icon_name, fg, ICON_S),
            t(label, T_META, fg).font(SANS_SEMI)
        ]
        .spacing(SP1)
        .align_y(Alignment::Center),
    )
    .padding([SP1, SP2 + 2.0])
    .style(move |_| surface(bg, bg, 12.0))
    .into()
}

/// Circular octicon badge for the PR Overview status/merge banner.
pub fn pr_status_icon_circle<'a, M: 'a>(kind: &'static str) -> Element<'a, M> {
    let (icon_name, c) = match kind {
        "ok" => ("check", GH_OPEN),
        "merged" => ("merged", GH_MERGED),
        "fail" => ("x", GH_CLOSED),
        "changes" => ("diff", GH_CLOSED),
        "pending" => ("dot", GH_PENDING),
        "draft" => ("draft", GH_DRAFT),
        _ => ("pr", GH_OPEN),
    };
    container(oi(icon_name, c, ICON_M))
        .center(32)
        .style(move |_| surface(Color { a: 0.16, ..c }, Color { a: 0.45, ..c }, 16.0))
        .into()
}

/// Border tint colour for review cards in the PR Viewer timeline.
pub fn pr_review_border_color(state: &str, alpha: f32) -> Color {
    match state {
        "APPROVED" => Color {
            a: alpha,
            ..GH_OPEN
        },
        "CHANGES_REQUESTED" => Color {
            a: alpha,
            ..GH_CLOSED
        },
        _ => LINE,
    }
}

/// Right-aligned review verdict octicon for the Reviewers sidebar.
pub fn pr_review_state_icon<'a, M: 'a>(state: &str) -> Element<'a, M> {
    match state {
        "APPROVED" => oi("check", GH_OPEN, ICON_S),
        "CHANGES_REQUESTED" => oi("x", GH_CLOSED, ICON_S),
        _ => oi("comment", FG_3, ICON_S),
    }
}

/// Five-block GitHub diffstat indicator (`+` green, `−` red, neutral grey).
pub fn pr_diffstat_bar<'a, M: 'a>(additions: u64, deletions: u64, blocks: usize) -> Element<'a, M> {
    let total = additions + deletions;
    let add_n = if total == 0 || additions == 0 {
        0
    } else if deletions == 0 {
        blocks
    } else {
        let raw = ((additions as f64 / total as f64) * blocks as f64).round() as usize;
        raw.clamp(1, blocks.saturating_sub(1))
    };
    let del_n = if total == 0 || deletions == 0 {
        0
    } else {
        blocks.saturating_sub(add_n)
    };
    let mut r = row![].spacing(2.0).align_y(Alignment::Center);
    for i in 0..blocks {
        let c = if i < add_n {
            POS
        } else if i < add_n + del_n {
            NEG
        } else {
            LINE_2
        };
        r = r.push(
            container(space().width(0).height(0))
                .width(7.0)
                .height(7.0)
                .style(move |_| surface(c, Color::TRANSPARENT, 2.0)),
        );
    }
    r.into()
}

/// Status colour for checks/merge labels inside PR components.
pub fn pr_status_color(kind: &'static str) -> Color {
    match kind {
        "ok" => GH_OPEN,
        "fail" => GH_CLOSED,
        "pending" => GH_PENDING,
        "merged" => GH_MERGED,
        _ => FG_2,
    }
}

/// Octicon for a single CI check run (`status` + `conclusion`) in GitHub's palette.
pub fn check_run_icon<'a, M: 'a>(status: &str, conclusion: &str) -> Element<'a, M> {
    if status != "COMPLETED" && !status.is_empty() {
        return oi("dot", GH_PENDING, ICON_S);
    }
    match conclusion {
        "SUCCESS" | "NEUTRAL" => oi("check", GH_OPEN, ICON_S),
        "SKIPPED" => oi("skip", GH_DRAFT, ICON_S),
        "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "CANCELLED" | "ACTION_REQUIRED" => {
            oi("x", GH_CLOSED, ICON_S)
        }
        _ => oi("dot", GH_PENDING, ICON_S),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_meta_skips_unknown_parts() {
        let mut v = IssueView {
            number: 197,
            title: String::new(),
            state: IssueState::Open,
            author: "mike".into(),
            age: "2d".into(),
            comments: 0,
        };
        assert_eq!(issue_meta(&v), "#197 · @mike · 2d ago");
        (v.author, v.age) = (String::new(), "—".into());
        assert_eq!(issue_meta(&v), "#197");
    }

    fn view(review: PrState, ci: Ci, age: &str) -> PrView {
        PrView {
            number: 7,
            title: String::new(),
            review,
            ci,
            add: 0,
            del: 0,
            age: age.into(),
            author: "mike".into(),
            reviewer: String::new(),
            comments: 0,
            closed: false,
        }
    }

    #[test]
    fn draft_and_merged_win_over_failing_ci() {
        let st = |r| view(r, Ci::Fail, "").state();
        assert_eq!(st(PrState::Draft), PrState::Draft);
        assert_eq!(st(PrState::Merged), PrState::Merged);
        assert_eq!(st(PrState::Approved), PrState::CiFailing);
    }

    #[test]
    fn meta_dates_the_update() {
        let m = |r, age, narrow, has| meta_text(&view(r, Ci::None, age), narrow, has);
        let open = PrState::ReviewRequired;
        assert_eq!(m(open, "5m", false, true), "#7 by mike · updated 5m ago");
        assert_eq!(m(open, "now", false, true), "#7 by mike · updated now");
        assert_eq!(m(open, "—", false, true), "#7 by mike");
        assert_eq!(
            m(PrState::Merged, "2d", false, false),
            "#7 by mike · merged · updated 2d ago"
        );
        assert_eq!(m(PrState::Merged, "2d", true, false), "#7 · merged 2d ago");
        assert_eq!(m(PrState::Approved, "now", true, true), "#7 now");
        assert_eq!(m(PrState::Approved, "—", true, true), "#7");
    }
}
