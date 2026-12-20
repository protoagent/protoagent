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
                            if let Some((a, r)) = tool_diff_header_stats(*kind, name, input, patch)
                            {
                                s.added += a;
                                s.removed += r;
                            }
                        }
                        ToolKind::Subagent => s.subagents += 1,
                        ToolKind::Ask | ToolKind::Plan | ToolKind::Other => s.other += 1,
                    }
                }
                _ => {}
            }
        }
        // Guard against out-of-order streams where a completed step appears after an active step.
        if let (Some(active), Some(last_done)) = (s.active_idx, s.last_done_idx) {
            if last_done > active {
                s.last_done_idx = items[..active].iter().rposition(|it| {
                    matches!(
                        it,
                        Item::Tool {
                            result: Some(_),
                            ..
                        }
                    )
                });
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
    let mut parts = Vec::new();
    let push = |parts: &mut Vec<String>, n: usize, one: &str, many: &str| {
        if n > 0 {
            parts.push(if n == 1 {
                format!("1 {one}")
            } else {
                format!("{n} {many}")
            });
        }
    };
    push(&mut parts, s.reads, "read", "reads");
    push(&mut parts, s.searches, "search", "searches");
    push(&mut parts, s.fetches, "fetch", "fetches");
    push(&mut parts, s.commands, "cmd", "cmds");
    push(&mut parts, s.edits, "edit", "edits");
    push(&mut parts, s.subagents, "agent", "agents");
    push(&mut parts, s.other, "action", "actions");
    if parts.is_empty() && s.thoughts > 0 {
        push(&mut parts, s.thoughts, "thought", "thoughts");
    }
    parts.join(", ")
}

/// Short single-line `(icon, name, target)` for the live activity ticker.
pub(super) fn compact_step_target(
    it: &Item,
    project_path: &str,
) -> (Option<&'static str>, String, String) {
    match it {
        Item::Thinking { .. } => (Some(ICON_SPARK), "Thought".to_string(), String::new()),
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
                if let Some(rest) = arg.strip_prefix(prefix) {
                    arg = rest.trim_start_matches('/').to_string();
                }
            }
            let max_chars = 64;
            if arg.chars().count() > max_chars {
                arg = arg.chars().take(max_chars - 1).collect::<String>() + "…";
            }
            (ic, name.clone(), arg)
        }
        _ => (None, String::new(), String::new()),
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
#[allow(clippy::too_many_arguments)]
pub(super) fn activity_group<'a>(
    pane: &'a TermScreen,
    base_idx: usize,
    group: &[Item],
    cache: &FeedRenderCache,
    agent_kind: AgentKind,
    controls: bool,
    keymap: &'a crate::keys_table::Keymap,
    input_blocked: bool,
) -> El<'a> {
    let stats = ActivityStats::from_slice(group);
    let state = stats.state();
    let is_running = state == SessionState::Running;
    let first_id = group.iter().find_map(|i| match i {
        Item::Tool { id, .. } => Some(id.as_str()),
        _ => None,
    });
    let fold_id = match first_id {
        Some(id) => format!("act-{id}"),
        None => format!("act-idx-{base_idx}"),
    };
    let open = pane.toggled.contains(&fold_id);
    let toggle = Msg::Term(TermMsg::FeedFold(pane.session.clone(), fold_id));
    let breakdown = activity_breakdown(&stats);

    let children_el = || -> El<'a> {
        let children: Vec<El<'a>> = group
            .iter()
            .enumerate()
            .map(|(k, i)| {
                item(
                    pane,
                    base_idx + k,
                    i,
                    cache,
                    agent_kind,
                    controls,
                    keymap,
                    input_blocked,
                )
            })
            .collect();
        container(Column::with_children(children).spacing(SP1))
            .padding(Padding::ZERO.left(SP3))
            .width(Length::Fill)
            .into()
    };

    if !is_running {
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
        .padding([SP1 + SP_XS, SP2])
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE, R_M));
        if !open {
            return head_card.into();
        }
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
    .padding([SP1 + SP_XS, SP2])
    .width(Length::Fill);

    if open {
        return column![
            container(head_el)
                .width(Length::Fill)
                .style(|_| surface(RAISED, LINE_2, R_M)),
            children_el(),
        ]
        .spacing(SP1)
        .width(Length::Fill)
        .into();
    }

    let mut bar = row![];
    let rem = stats.total_steps.saturating_sub(stats.done_steps);
    if stats.done_steps > 0 {
        bar = bar.push(
            container(space::horizontal())
                .height(2)
                .width(Length::FillPortion(stats.done_steps as u16))
                .style(|_| container::Style {
                    background: Some(Background::Color(FG_3)),
                    ..Default::default()
                }),
        );
    }
    if rem > 0 {
        bar = bar.push(
            container(space::horizontal())
                .height(2)
                .width(Length::FillPortion(rem as u16))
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

    let mut ticker: Vec<El<'a>> = Vec::new();
    if let Some(prev) = stats.last_done_idx.and_then(|i| group.get(i)) {
        let (_, name, arg) = compact_step_target(prev, &pane.project.path);
        let mut r = row![
            state_mark(SessionState::Done),
            t(name, fs(T_CAP), FG_3).font(MONO),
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
        let (ic, name, arg) = compact_step_target(curr, &pane.project.path);
        let mut r = row![t("↳", fs(T_CAP), FG_3)]
            .spacing(SP1 + SP_XS)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if let Some(ic) = ic {
            r = r.push(icon(ic, 12.0, FG_2));
        }
        r = r.push(t(name, fs(T_META), FG).font(MONO_SEMI));
        if !arg.is_empty() {
            r = r.push(
                container(t(arg, fs(T_META), FG_2).font(MONO).wrapping(Wrapping::None))
                    .width(Length::Fill)
                    .clip(true),
            );
        }
        ticker.push(r.into());
    }

    let ticker_box = container(Column::with_children(ticker).spacing(SP1))
        .padding([SP1 + SP_XS, SP3])
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(DEPTH)),
            ..Default::default()
        });

    container(column![head_el, bar.width(Length::Fill), ticker_box])
        .width(Length::Fill)
        .clip(true)
        .style(|_| surface(RAISED, LINE_2, R_M))
        .into()
}
