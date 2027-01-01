//! Compact docked status card for subagents (`Agent` / `Task` / `invoke_subagent`) above the
//! headless feed composer, keeping running and current-turn failed subagents visible once inline
//! tool cards have scrolled away.

use super::*;
use components::fit;
use iced::widget::{column, mouse_area, row, scrollable};
use protoagent_core::feed::SubagentStatus;

/// Key stored in `TermScreen::toggled` to remember whether completed, stopped, and earlier-turn
/// failed subagents are expanded.
const SUBAGENTS_DONE_KEY: &str = "__feed_subagents_done__";

/// Maximum characters displayed for a subagent title before adding an ellipsis.
const TITLE_MAX_CHARS: usize = 48;

/// Maximum rows shown without scrolling inside the docked card.
const MAX_VISIBLE_ROWS: usize = 4;

/// Fixed height cap for the scrollable rows container once `visible_rows.len() > MAX_VISIBLE_ROWS`.
const MAX_ROWS_HEIGHT: f32 = 120.0;

/// Summary of one subagent call extracted from the full `feed.items` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SubagentSummary {
    pub id: String,
    pub title: String,
    pub state: SessionState,
    pub steps: usize,
    pub last_step: Option<String>,
    /// True when the subagent belongs to the latest real user turn (ignoring `<task-notification>`).
    pub from_current_turn: bool,
}

/// Truncate `s` to at most `max_chars` Unicode scalar values, appending `…` when trimmed.
fn truncate_title(s: &str, max_chars: usize) -> String {
    let first_line = s.lines().next().unwrap_or_default().trim();
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = first_line.chars();
    let head: String = chars.by_ref().take(max_chars.saturating_sub(1)).collect();
    match chars.next() {
        None => head,
        Some(last) => {
            if chars.next().is_none() {
                let mut full = head;
                full.push(last);
                full
            } else {
                let mut out = head;
                out.push('…');
                out
            }
        }
    }
}

/// True for synthetic Claude `<task-notification>` user items that should not advance the turn boundary.
fn is_task_notification_user(item: &Item) -> bool {
    matches!(item, Item::User { text, .. } if text.trim_start().starts_with("<task-notification>"))
}

/// Resolve the display [`SessionState`] for a subagent tool call.
///
/// Background launches keep `SubagentStatus::Running` even after their immediate `tool_result`;
/// when the session itself is no longer `busy`, any still-running or unfinished call is shown as
/// `Stopped` so a dead session never leaves a lingering Stop button.
fn resolve_state(
    subagent_status: Option<SubagentStatus>,
    has_result: bool,
    is_error: bool,
    busy: bool,
) -> SessionState {
    match subagent_status {
        Some(SubagentStatus::Running) => {
            if busy {
                SessionState::Running
            } else {
                SessionState::Stopped
            }
        }
        Some(SubagentStatus::Completed) => SessionState::Done,
        Some(SubagentStatus::Failed) => SessionState::Error,
        Some(SubagentStatus::Stopped) => SessionState::Stopped,
        None if !has_result => {
            if busy {
                SessionState::Running
            } else {
                SessionState::Stopped
            }
        }
        None if is_error => SessionState::Error,
        None => SessionState::Done,
    }
}

/// Extract all `ToolKind::Subagent` calls from `items` in chronological order.
pub(super) fn collect_subagents(items: &[Item], busy: bool) -> Vec<SubagentSummary> {
    let last_user_idx = items
        .iter()
        .rposition(|it| matches!(it, Item::User { .. }) && !is_task_notification_user(it));
    let mut out = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if let Item::Tool {
            id,
            name,
            kind,
            input,
            result,
            is_error,
            substeps,
            subagent_status,
            ..
        } = item
        {
            if kind.resolve(name) != ToolKind::Subagent {
                continue;
            }
            let state = resolve_state(*subagent_status, result.is_some(), *is_error, busy);
            let raw_title = ["description", "name", "prompt"]
                .iter()
                .find_map(|k| input[*k].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(name.as_str());
            let title = truncate_title(raw_title, TITLE_MAX_CHARS);
            let last_step = substeps.last().map(|s| {
                let summary_line = s.summary.lines().next().unwrap_or_default().trim();
                if summary_line.is_empty() {
                    s.name.clone()
                } else {
                    format!("{} {summary_line}", s.name)
                }
            });
            let from_current_turn = last_user_idx.is_none_or(|u| idx > u);
            out.push(SubagentSummary {
                id: id.clone(),
                title,
                state,
                steps: substeps.len(),
                last_step,
                from_current_turn,
            });
        }
    }
    out
}

fn is_default_visible(sub: &SubagentSummary) -> bool {
    sub.state == SessionState::Running
        || (sub.state == SessionState::Error && sub.from_current_turn)
}

fn steps_label(n: usize) -> String {
    if n == 1 {
        "1 step".to_string()
    } else {
        format!("{n} steps")
    }
}

/// Count subagents by state and return `(summary_text, collapsible_count)`.
fn summary_counts(subagents: &[SubagentSummary]) -> (String, usize) {
    let mut running = 0usize;
    let mut failed = 0usize;
    let mut stopped = 0usize;
    let mut done = 0usize;
    let mut collapsible = 0usize;
    for s in subagents {
        if !is_default_visible(s) {
            collapsible += 1;
        }
        match s.state {
            SessionState::Running => running += 1,
            SessionState::Error => failed += 1,
            SessionState::Stopped => stopped += 1,
            _ => done += 1,
        }
    }
    let mut parts = Vec::with_capacity(4);
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if stopped > 0 {
        parts.push(format!("{stopped} stopped"));
    }
    if done > 0 {
        parts.push(format!("{done} done"));
    }
    (parts.join(" · "), collapsible)
}

fn stop_control<'a>(pane: &TermScreen, controls: bool, sub: &SubagentSummary) -> Option<El<'a>> {
    if !controls || sub.state != SessionState::Running || sub.id.is_empty() {
        return None;
    }
    if pane.stopping_tasks.contains(&sub.id) {
        Some(t("stopping…", fs(T_CAP), FG_3).into())
    } else {
        Some(
            icon_btn_s(
                ICON_STOP,
                Kind::Quiet,
                Msg::Term(TermMsg::FeedStopTask(pane.session.clone(), sub.id.clone())),
            )
            .into(),
        )
    }
}

fn subagent_row<'a>(
    pane: &TermScreen,
    controls: bool,
    reserve_stop_slot: bool,
    sub: &SubagentSummary,
) -> El<'a> {
    let running = sub.state == SessionState::Running;
    let title_color = if matches!(sub.state, SessionState::Done | SessionState::Stopped) {
        FG_2
    } else {
        FG
    };
    let mut r = row![
        state_mark(sub.state),
        t(sub.title.clone(), fs(T_META), title_color).font(if running { SANS_SEMI } else { SANS }),
    ]
    .spacing(SP1 + SP_XS)
    .align_y(Alignment::Center);

    if let Some(ref last) = sub.last_step {
        r = r.push(
            row![
                icon(ICON_SUBSTEP, 11.0, FG_3),
                container(fit(last.clone(), fs(T_CAP), FG_3, MONO)).width(Length::Fill),
            ]
            .spacing(SP_XS)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        );
    } else {
        r = r.push(space::horizontal());
    }

    if sub.steps > 0 {
        r = r.push(t(steps_label(sub.steps), fs(T_CAP), FG_3).font(MONO));
    }
    if let Some(stop) = stop_control(pane, controls, sub) {
        r = r.push(stop);
    } else if reserve_stop_slot {
        r = r.push(space::horizontal().width(theme::H_CTL_S));
    }
    r.into()
}

/// Render the docked subagent status card above the composer.
///
/// Running and current-turn failed subagents are always shown as rows with their latest substep;
/// completed, stopped, and earlier-turn failed subagents are summarized in the header count and
/// can be expanded/collapsed by clicking it. The rows area scrolls past `MAX_VISIBLE_ROWS`.
pub(super) fn render_subagents<'a>(
    pane: &TermScreen,
    controls: bool,
    subagents: &[SubagentSummary],
) -> Option<El<'a>> {
    if subagents.is_empty() {
        return None;
    }
    let (counts, collapsible_count) = summary_counts(subagents);
    let expanded = collapsible_count > 0 && pane.toggled.contains(SUBAGENTS_DONE_KEY);

    let mut header_row = row![].spacing(SP1).align_y(Alignment::Center);
    if collapsible_count > 0 {
        header_row = header_row.push(chevron(expanded));
    }
    header_row = header_row
        .push(icon(ICON_SPARK, 13.0, FG_3))
        .push(t("Subagents", fs(T_CAP), FG_2).font(SANS_SEMI))
        .push(t("·", fs(T_CAP), FG_3))
        .push(t(counts, fs(T_CAP), FG_3));

    let header_box = container(header_row)
        .padding([SP1 + SP_XS, SP2 + SP_XS])
        .width(Length::Fill);
    let header_el: El<'a> = if collapsible_count > 0 {
        mouse_area(header_box)
            .on_press(Msg::Term(TermMsg::FeedFold(
                pane.session.clone(),
                SUBAGENTS_DONE_KEY.to_string(),
            )))
            .interaction(iced::mouse::Interaction::Pointer)
            .into()
    } else {
        header_box.into()
    };

    let visible_rows: Vec<&SubagentSummary> = subagents
        .iter()
        .filter(|s| expanded || is_default_visible(s))
        .collect();

    let mut card_col = column![header_el];
    if !visible_rows.is_empty() {
        card_col = card_col.push(
            container(space::horizontal())
                .width(Length::Fill)
                .height(1)
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE)),
                    ..Default::default()
                }),
        );
        let reserve_stop_slot = controls
            && visible_rows
                .iter()
                .any(|s| s.state == SessionState::Running && !s.id.is_empty());
        let needs_scroll = visible_rows.len() > MAX_VISIBLE_ROWS;
        let mut rows_col = Column::new().spacing(SP1);
        for sub in visible_rows {
            rows_col = rows_col.push(subagent_row(pane, controls, reserve_stop_slot, sub));
        }
        let rows_inner = container(rows_col)
            .padding([SP1 + SP_XS, SP2 + SP_XS])
            .width(Length::Fill);
        let rows_el: El<'a> = if needs_scroll {
            scrollable(rows_inner)
                .height(Length::Fixed(MAX_ROWS_HEIGHT))
                .width(Length::Fill)
                .into()
        } else {
            rows_inner.into()
        };
        card_col = card_col.push(rows_el);
    }

    let card = container(card_col)
        .width(Length::Fill)
        .clip(true)
        .style(|_| surface(RAISED, LINE_2, R_M));

    Some(
        container(container(card).max_width(read_width()))
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .padding(Padding {
                top: SP1,
                right: SP3,
                bottom: SP1,
                left: SP3,
            })
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::feed::Feed;
    use serde_json::json;

    fn tool_item(
        id: &str,
        name: &str,
        kind: ToolKind,
        input: Value,
        result: Option<&str>,
        is_error: bool,
        substeps: Vec<SubStep>,
    ) -> Item {
        Item::Tool {
            id: id.to_string(),
            name: name.to_string(),
            kind,
            input,
            result: result.map(str::to_string),
            is_error,
            patch: Vec::new(),
            substeps,
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        }
    }

    #[test]
    fn collect_subagents_filters_and_maps_states() {
        let items = vec![
            tool_item(
                "r1",
                "Read",
                ToolKind::Read,
                json!({"file_path": "a.rs"}),
                Some("ok"),
                false,
                vec![],
            ),
            tool_item(
                "ag1",
                "Agent",
                ToolKind::Subagent,
                json!({"description": "Done task"}),
                Some("ok"),
                false,
                vec![SubStep {
                    name: "Read".into(),
                    summary: "a.rs".into(),
                }],
            ),
            tool_item(
                "ag2",
                "invoke_subagent",
                ToolKind::Other,
                json!({"name": "Running task"}),
                None,
                false,
                vec![
                    SubStep {
                        name: "Grep".into(),
                        summary: "foo".into(),
                    },
                    SubStep {
                        name: "Bash".into(),
                        summary: "cargo test\nextra line".into(),
                    },
                ],
            ),
            tool_item(
                "ag3",
                "Task",
                ToolKind::Subagent,
                json!({"prompt": "  \n"}),
                Some("boom"),
                true,
                vec![SubStep {
                    name: "Read".into(),
                    summary: String::new(),
                }],
            ),
        ];

        let got = collect_subagents(&items, true);
        assert_eq!(got.len(), 3);

        assert_eq!(got[0].id, "ag1");
        assert_eq!(got[0].title, "Done task");
        assert_eq!(got[0].state, SessionState::Done);
        assert_eq!(got[0].steps, 1);
        assert_eq!(got[0].last_step.as_deref(), Some("Read a.rs"));

        assert_eq!(got[1].id, "ag2");
        assert_eq!(got[1].title, "Running task");
        assert_eq!(got[1].state, SessionState::Running);
        assert_eq!(got[1].steps, 2);
        assert_eq!(got[1].last_step.as_deref(), Some("Bash cargo test"));

        assert_eq!(got[2].id, "ag3");
        assert_eq!(got[2].title, "Task");
        assert_eq!(got[2].state, SessionState::Error);
        assert_eq!(got[2].steps, 1);
        assert_eq!(got[2].last_step.as_deref(), Some("Read"));

        assert_eq!(
            summary_counts(&got),
            ("1 running · 1 failed · 1 done".into(), 1)
        );
    }

    #[test]
    fn background_launch_stays_running_while_busy_and_stops_when_idle() {
        let feed = Feed::from_lines([
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"Start background agent"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"bg1","name":"Agent","input":{"description":"Fix parallel steps","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"bg1","content":"Async agent launched successfully.\nagentId: a7f2c1","is_error":false}]},"tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"a7f2c1"}}"#,
            r#"{"type":"result","subtype":"success","total_cost_usd":0.25}"#,
        ]);

        let active = collect_subagents(&feed.items, true);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].state, SessionState::Running);
        assert!(is_default_visible(&active[0]));
        assert_eq!(summary_counts(&active), ("1 running".into(), 0));

        let idle = collect_subagents(&feed.items, false);
        assert_eq!(idle.len(), 1);
        assert_eq!(idle[0].state, SessionState::Stopped);
        assert!(!is_default_visible(&idle[0]));
        assert_eq!(summary_counts(&idle), ("1 stopped".into(), 1));
    }

    #[test]
    fn earlier_turn_failures_collapse_while_current_turn_stays_visible() {
        let feed = Feed::from_lines([
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"First turn"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"old_err","name":"Agent","input":{"description":"Old failure"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"old_err","content":"boom","is_error":true}]}}"#,
            r#"{"type":"user","uuid":"u2","message":{"role":"user","content":"Second turn"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"cur_err","name":"Agent","input":{"description":"Current failure"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"cur_err","content":"boom","is_error":true}]}}"#,
            r#"{"type":"user","uuid":"n1","message":{"role":"user","content":"<task-notification>\n<task-id>other</task-id>\n<status>completed</status>\n</task-notification>"}}"#,
        ]);

        let got = collect_subagents(&feed.items, true);
        assert_eq!(got.len(), 2);
        assert!(!got[0].from_current_turn);
        assert!(!is_default_visible(&got[0]));
        assert!(got[1].from_current_turn);
        assert!(is_default_visible(&got[1]));
        assert_eq!(summary_counts(&got), ("2 failed".into(), 1));
    }

    #[test]
    fn truncate_title_uses_ellipsis_only_when_longer() {
        let exact = "a".repeat(TITLE_MAX_CHARS);
        assert_eq!(truncate_title(&exact, TITLE_MAX_CHARS), exact);

        let longer = format!("{exact}x");
        let got = truncate_title(&longer, TITLE_MAX_CHARS);
        assert_eq!(got.chars().count(), TITLE_MAX_CHARS);
        assert!(got.ends_with('…'));

        assert_eq!(
            truncate_title("first line\nsecond line", TITLE_MAX_CHARS),
            "first line"
        );
    }

    #[test]
    fn summary_counts_omits_zero_buckets() {
        let only_done = vec![SubagentSummary {
            id: "1".into(),
            title: "t".into(),
            state: SessionState::Done,
            steps: 0,
            last_step: None,
            from_current_turn: true,
        }];
        assert_eq!(summary_counts(&only_done), ("1 done".into(), 1));

        let running_only = vec![SubagentSummary {
            id: "2".into(),
            title: "t".into(),
            state: SessionState::Running,
            steps: 3,
            last_step: None,
            from_current_turn: true,
        }];
        assert_eq!(summary_counts(&running_only), ("1 running".into(), 0));
    }
}
