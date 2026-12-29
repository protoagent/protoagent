//! Compact docked status card for subagents (`Agent` / `Task` / `invoke_subagent`) above the
//! headless feed composer, keeping running and failed subagents visible once inline tool cards
//! have scrolled away.

use super::*;
use components::fit;
use iced::widget::{column, mouse_area, row};

/// Key stored in `TermScreen::toggled` to remember whether completed subagents are expanded.
const SUBAGENTS_DONE_KEY: &str = "__feed_subagents_done__";

/// Maximum characters displayed for a subagent title before adding an ellipsis.
const TITLE_MAX_CHARS: usize = 48;

/// Summary of one subagent call extracted from the full `feed.items` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SubagentSummary {
    pub id: String,
    pub title: String,
    pub state: SessionState,
    pub steps: usize,
    pub last_step: Option<String>,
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

/// Extract all `ToolKind::Subagent` calls from `items` in chronological order.
pub(super) fn collect_subagents(items: &[Item]) -> Vec<SubagentSummary> {
    let mut out = Vec::new();
    for item in items {
        if let Item::Tool {
            id,
            name,
            kind,
            input,
            result,
            is_error,
            substeps,
            ..
        } = item
        {
            if kind.resolve(name) != ToolKind::Subagent {
                continue;
            }
            let state = match (result, *is_error) {
                (None, _) => SessionState::Running,
                (Some(_), true) => SessionState::Error,
                (Some(_), false) => SessionState::Done,
            };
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
            out.push(SubagentSummary {
                id: id.clone(),
                title,
                state,
                steps: substeps.len(),
                last_step,
            });
        }
    }
    out
}

fn steps_label(n: usize) -> String {
    if n == 1 {
        "1 step".to_string()
    } else {
        format!("{n} steps")
    }
}

/// Count subagents by state and return `(summary_text, done_count)`.
fn summary_counts(subagents: &[SubagentSummary]) -> (String, usize) {
    let mut running = 0usize;
    let mut failed = 0usize;
    let mut done = 0usize;
    for s in subagents {
        match s.state {
            SessionState::Running => running += 1,
            SessionState::Error => failed += 1,
            _ => done += 1,
        }
    }
    let mut parts = Vec::with_capacity(3);
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if done > 0 {
        parts.push(format!("{done} done"));
    }
    (parts.join(" · "), done)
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
    let title_color = if sub.state == SessionState::Done {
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
        let prefix = format!("↳ {last}");
        r = r.push(container(fit(prefix, fs(T_CAP), FG_3, MONO)).width(Length::Fill));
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
/// Running and failed subagents are always shown as rows with their latest substep; completed
/// subagents are summarized in the header count and can be expanded/collapsed by clicking it.
pub(super) fn render_subagents<'a>(
    pane: &TermScreen,
    controls: bool,
    subagents: &[SubagentSummary],
) -> Option<El<'a>> {
    if subagents.is_empty() {
        return None;
    }
    let (counts, done_count) = summary_counts(subagents);
    let show_done = done_count > 0 && pane.toggled.contains(SUBAGENTS_DONE_KEY);

    let mut header_row = row![].spacing(SP1).align_y(Alignment::Center);
    if done_count > 0 {
        header_row = header_row.push(chevron(show_done));
    }
    header_row = header_row
        .push(icon(ICON_SPARK, 13.0, FG_3))
        .push(t("Subagents", fs(T_CAP), FG_2).font(SANS_SEMI))
        .push(t("·", fs(T_CAP), FG_3))
        .push(t(counts, fs(T_CAP), FG_3));

    let header_box = container(header_row)
        .padding([SP1 + SP_XS, SP2 + SP_XS])
        .width(Length::Fill);
    let header_el: El<'a> = if done_count > 0 {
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
        .filter(|s| show_done || s.state != SessionState::Done)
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
        let mut rows_col = Column::new().spacing(SP1);
        for sub in visible_rows {
            rows_col = rows_col.push(subagent_row(pane, controls, reserve_stop_slot, sub));
        }
        card_col = card_col.push(
            container(rows_col)
                .padding([SP1 + SP_XS, SP2 + SP_XS])
                .width(Length::Fill),
        );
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

        let got = collect_subagents(&items);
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
        }];
        assert_eq!(summary_counts(&only_done), ("1 done".into(), 1));

        let running_only = vec![SubagentSummary {
            id: "2".into(),
            title: "t".into(),
            state: SessionState::Running,
            steps: 3,
            last_step: None,
        }];
        assert_eq!(summary_counts(&running_only), ("1 running".into(), 0));
    }
}
