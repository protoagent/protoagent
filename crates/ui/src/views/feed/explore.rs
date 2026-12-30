//! Focus View activity grouping: consecutive runs of 2+ tool calls (with interleaved
//! `Thinking` traces) collapse into a live card while running and a 1-line summary once settled.

use super::*;
use iced::widget::{column, row};

/// Whether `item` belongs inside a grouped activity run (tools and thinking traces).
pub(super) fn is_activity_item(item: &Item) -> bool {
    matches!(item, Item::Thinking { .. } | Item::Tool { .. })
}

/// Whether `item` is a tool call (used to ensure runs contain at least 2 real steps).
pub(super) fn is_tool_item(item: &Item) -> bool {
    matches!(item, Item::Tool { .. })
}

/// Aggregated statistics for a consecutive run of agent activity items.
#[derive(Default)]
pub(super) struct ActivityStats {
    pub total_steps: usize,
    pub done_steps: usize,
    pub errors: usize,
    pub reads: usize,
    pub searches: usize,
    pub fetches: usize,
    pub commands: usize,
    pub edits: usize,
    pub subagents: usize,
    pub thoughts: usize,
    pub other: usize,
    pub added: usize,
    pub removed: usize,
    pub active_idx: Option<usize>,
    pub last_done_idx: Option<usize>,
}

impl ActivityStats {
    pub(super) fn from_slice(items: &[Item]) -> Self {
        let mut s = Self::default();
        let mut tool_count = 0usize;
        for (i, it) in items.iter().enumerate() {
            match it {
                Item::Thinking { .. } => s.thoughts += 1,
                Item::Tool {
                    name,
                    kind,
                    input,
                    result,
                    is_error,
                    patch,
                    ..
                } => {
                    tool_count += 1;
                    if result.is_some() {
                        s.done_steps += 1;
                        s.last_done_idx = Some(i);
                    } else {
                        s.active_idx = Some(i);
                    }
                    if *is_error {
                        s.errors += 1;
                    }
                    match kind.resolve(name) {
                        ToolKind::Read => s.reads += 1,
                        ToolKind::Search => s.searches += 1,
                        ToolKind::Fetch => s.fetches += 1,
                        ToolKind::Shell => s.commands += 1,
                        ToolKind::Edit | ToolKind::Write => {
                            s.edits += 1;
                            if !*is_error {
                                if let Some((a, r)) =
                                    tool_diff_header_stats(*kind, name, input, patch)
                                {
                                    s.added += a;
                                    s.removed += r;
                                }
                            }
                        }
                        ToolKind::Subagent => s.subagents += 1,
                        ToolKind::Ask | ToolKind::Plan | ToolKind::Other => s.other += 1,
                    }
                }
                _ => {}
            }
        }
        s.total_steps = if tool_count > 0 {
            tool_count
        } else {
            items.len()
        };
        s
    }

    pub(super) fn state(&self) -> SessionState {
        if self.active_idx.is_some() {
            SessionState::Running
        } else if self.errors > 0 {
            SessionState::Error
        } else {
            SessionState::Done
        }
    }
}

/// Concise breakdown of step kinds (e.g. `5 reads, 3 cmds, 1 action`), summing to `total_steps`.
pub(super) fn activity_breakdown(s: &ActivityStats) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let push = |out: &mut String, n: usize, one: &str, many: &str| {
        if n > 0 {
            if !out.is_empty() {
                out.push_str(", ");
            }
            let unit = if n == 1 { one } else { many };
            let _ = write!(out, "{n} {unit}");
        }
    };
    push(&mut out, s.reads, "read", "reads");
    push(&mut out, s.searches, "search", "searches");
    push(&mut out, s.fetches, "fetch", "fetches");
    push(&mut out, s.commands, "cmd", "cmds");
    push(&mut out, s.edits, "edit", "edits");
    push(&mut out, s.subagents, "agent", "agents");
    push(&mut out, s.other, "action", "actions");
    if out.is_empty() && s.thoughts > 0 {
        push(&mut out, s.thoughts, "thought", "thoughts");
    }
    out
}

/// Short single-line `(icon, name, target)` for the live activity ticker.
pub(super) fn compact_step_target<'a>(
    it: &'a Item,
    project_path: &str,
) -> (Option<&'static str>, &'a str, String) {
    match it {
        Item::Thinking { .. } => (Some(ICON_SPARK), "Thought", String::new()),
        Item::Tool {
            name, kind, input, ..
        } => {
            let resolved = kind.resolve(name);
            let ic = match resolved {
                ToolKind::Shell => Some(ICON_TERM),
                ToolKind::Read => Some(ICON_FILE),
                ToolKind::Search => Some(ICON_SEARCH),
                ToolKind::Edit | ToolKind::Write => Some(ICON_EDIT),
                ToolKind::Fetch => Some(ICON_SYMLINK),
                ToolKind::Subagent => Some(ICON_SPARK),
                ToolKind::Ask | ToolKind::Plan | ToolKind::Other => None,
            };
            let mut arg = summary(input);
            let prefix = project_path.trim_end_matches('/');
            if !prefix.is_empty() {
                if let Some(rest) = arg
                    .strip_prefix(prefix)
                    .and_then(|r| r.strip_prefix('/'))
                    .filter(|r| !r.is_empty())
                {
                    arg = rest.to_string();
                }
            }
            let max_chars = 64;
            if arg.chars().count() > max_chars {
                arg = arg.chars().take(max_chars - 1).collect::<String>() + "…";
            }
            (ic, name.as_str(), arg)
        }
        _ => (None, "", String::new()),
    }
}

fn step_count_label(n: usize) -> String {
    if n == 1 {
        "1 step".to_string()
    } else {
        format!("{n} steps")
    }
}

fn diff_stats_row<'a>(added: usize, removed: usize) -> Option<El<'a>> {
    if added == 0 && removed == 0 {
        return None;
    }
    let mut r = row![].spacing(SP1).align_y(Alignment::Center);
    if added > 0 {
        r = r.push(t(format!("+{added}"), fs(T_CAP), theme::POS).font(MONO));
    }
    if removed > 0 {
        r = r.push(t(format!("−{removed}"), fs(T_CAP), theme::NEG).font(MONO));
    }
    Some(r.into())
}

fn error_badge<'a>(errors: usize) -> Option<El<'a>> {
    if errors == 0 {
        return None;
    }
    let label = if errors == 1 {
        "1 error".to_string()
    } else {
        format!("{errors} errors")
    };
    Some(state_word_at(SessionState::Error, &label, fs(T_CAP)).into())
}

/// Live Activity Card for a consecutive run of 2+ tool calls (and interleaved `Thinking` traces):
/// shows a `Working` header, static `2px` progress bar, and `DEPTH` ticker while running;
/// auto-collapses to a single `RAISED` summary line once settled.
pub(super) fn activity_group<'c, 'e>(
    rcx: CardRenderCtx<'c, 'e>,
    base_idx: usize,
    group: &[Item],
) -> El<'e> {
    let ctx = rcx.state;
    let stats = ActivityStats::from_slice(group);
    let state = stats.state();
    let is_running = state == SessionState::Running;
    let first_id = group.iter().find_map(|i| match i {
        Item::Tool { id, .. } if !id.is_empty() => Some(id.as_str()),
        _ => None,
    });
    let fold_id = match first_id {
        Some(id) => format!("act-{id}"),
        None => format!("act-idx-{base_idx}"),
    };
    let open = ctx.is_toggled(&fold_id);
    let toggle = Msg::Term(TermMsg::FeedFold(ctx.session().clone(), fold_id));
    let breakdown = activity_breakdown(&stats);

    let children_el = || -> El<'e> {
        let children: Vec<El<'e>> = group
            .iter()
            .enumerate()
            .map(|(k, i)| item(rcx, base_idx + k, i))
            .collect();
        row![
            container(space::vertical())
                .width(2)
                .height(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE_2)),
                    ..Default::default()
                }),
            container(Column::with_children(children).spacing(SP1))
                .padding(Padding::ZERO.left(SP3))
                .width(Length::Fill),
        ]
        .height(Length::Shrink)
        .width(Length::Fill)
        .into()
    };

    if !is_running {
        if !open {
            let mut r = row![
                chevron(false),
                t(step_count_label(stats.total_steps), fs(T_META), FG_3),
            ]
            .spacing(SP1 + SP_XS)
            .align_y(Alignment::Center)
            .width(Length::Fill);
            let mut icons = row![].spacing(SP1).align_y(Alignment::Center);
            if stats.reads > 0 || stats.edits > 0 {
                icons = icons.push(icon(ICON_FILE, 12.0, FG_3));
            }
            if stats.searches > 0 {
                icons = icons.push(icon(ICON_SEARCH, 12.0, FG_3));
            }
            if stats.commands > 0 {
                icons = icons.push(icon(ICON_TERM, 12.0, FG_3));
            }
            if stats.subagents > 0 {
                icons = icons.push(icon(ICON_SPARK, 12.0, FG_3));
            }
            r = r.push(icons).push(space::horizontal());
            if let Some(err) = error_badge(stats.errors) {
                r = r.push(err);
            }
            if let Some(ds) = diff_stats_row(stats.added, stats.removed) {
                r = r.push(ds);
            }
            return container(
                mouse_area(r)
                    .on_press(toggle)
                    .interaction(iced::mouse::Interaction::Pointer),
            )
            .padding([SP1, 0.0])
            .width(Length::Fill)
            .into();
        }
        let mut r = row![
            chevron(open),
            state_mark(state),
            t(step_count_label(stats.total_steps), fs(T_META), FG_2).font(SANS_SEMI),
        ]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        if !breakdown.is_empty() {
            r = r.push(t("·", fs(T_META), FG_3)).push(
                container(t(breakdown, fs(T_META), FG_3).wrapping(Wrapping::None))
                    .width(Length::Fill)
                    .clip(true),
            );
        } else {
            r = r.push(space::horizontal());
        }
        if let Some(err) = error_badge(stats.errors) {
            r = r.push(err);
        }
        if let Some(ds) = diff_stats_row(stats.added, stats.removed) {
            r = r.push(ds);
        }
        let head_card = container(
            mouse_area(r)
                .on_press(toggle)
                .interaction(iced::mouse::Interaction::Pointer),
        )
        .padding([SP1, SP1])
        .width(Length::Fill);
        return column![head_card, children_el()]
            .spacing(SP1)
            .width(Length::Fill)
            .into();
    }

    let mut head_row = row![
        chevron(open),
        state_mark(SessionState::Running),
        t("Working", fs(T_META), FG).font(SANS_SEMI),
        t("·", fs(T_META), FG_3),
        t(step_count_label(stats.total_steps), fs(T_META), FG_2),
    ]
    .spacing(SP1 + SP_XS)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    if !breakdown.is_empty() {
        head_row = head_row.push(t("·", fs(T_META), FG_3)).push(
            container(t(breakdown, fs(T_CAP), FG_3).wrapping(Wrapping::None))
                .width(Length::Fill)
                .clip(true),
        );
    } else {
        head_row = head_row.push(space::horizontal());
    }
    if let Some(err) = error_badge(stats.errors) {
        head_row = head_row.push(err);
    }
    head_row = head_row.push(
        t(
            format!("{}/{}", stats.done_steps, stats.total_steps),
            fs(T_CAP),
            FG_3,
        )
        .font(MONO),
    );

    let head_el = container(
        mouse_area(head_row)
            .on_press(toggle)
            .interaction(iced::mouse::Interaction::Pointer),
    )
    .padding([SP1, SP1])
    .width(Length::Fill);

    if open {
        return column![head_el, children_el()]
            .spacing(SP1)
            .width(Length::Fill)
            .into();
    }

    let mut bar = row![];
    let rem = stats.total_steps.saturating_sub(stats.done_steps);
    if stats.done_steps > 0 {
        let done_portion = u16::try_from(stats.done_steps).unwrap_or(u16::MAX);
        bar = bar.push(
            container(space::horizontal())
                .height(2)
                .width(Length::FillPortion(done_portion))
                .style(|_| container::Style {
                    background: Some(Background::Color(FG_3)),
                    ..Default::default()
                }),
        );
    }
    if rem > 0 {
        let rem_portion = u16::try_from(rem).unwrap_or(u16::MAX);
        bar = bar.push(
            container(space::horizontal())
                .height(2)
                .width(Length::FillPortion(rem_portion))
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE_2)),
                    ..Default::default()
                }),
        );
    } else if stats.done_steps == 0 {
        bar = bar.push(
            container(space::horizontal())
                .height(2)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE_2)),
                    ..Default::default()
                }),
        );
    }

    let mut ticker: Vec<El<'e>> = Vec::new();
    if let Some(prev) = stats.last_done_idx.and_then(|i| group.get(i)) {
        let prev_state = if matches!(prev, Item::Tool { is_error: true, .. }) {
            SessionState::Error
        } else {
            SessionState::Done
        };
        let (_, name, arg) = compact_step_target(prev, ctx.project_path());
        let mut r = row![
            state_mark(prev_state),
            t(name.to_string(), fs(T_CAP), FG_3).font(MONO),
        ]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        if !arg.is_empty() {
            r = r.push(
                container(t(arg, fs(T_CAP), FG_3).font(MONO).wrapping(Wrapping::None))
                    .width(Length::Fill)
                    .clip(true),
            );
        }
        ticker.push(r.into());
    }
    if let Some(curr) = stats.active_idx.and_then(|i| group.get(i)) {
        let (ic, name, arg) = compact_step_target(curr, ctx.project_path());
        let mut r = row![icon(ICON_SUBSTEP, 11.0, FG_3)]
            .spacing(SP1 + SP_XS)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if let Some(ic) = ic {
            r = r.push(icon(ic, 12.0, FG_2));
        }
        r = r.push(t(name.to_string(), fs(T_META), FG).font(MONO_SEMI));
        if !arg.is_empty() {
            r = r.push(
                container(t(arg, fs(T_META), FG_2).font(MONO).wrapping(Wrapping::None))
                    .width(Length::Fill)
                    .clip(true),
            );
        }
        ticker.push(r.into());
    }

    let ticker_list = row![
        container(space::vertical())
            .width(2)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(LINE_2)),
                ..Default::default()
            }),
        container(Column::with_children(ticker).spacing(SP1))
            .padding([SP1, SP3])
            .width(Length::Fill),
    ]
    .height(Length::Shrink)
    .width(Length::Fill);
    column![head_el, bar.width(Length::Fill), ticker_list]
        .spacing(SP1)
        .width(Length::Fill)
        .into()
}
