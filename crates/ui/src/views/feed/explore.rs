//! Runs of read-only tool calls (reads, searches, listings) folded into one explore line.

use super::*;
use iced::widget::{column, row};

/// Whether `item` is a completed, non-errored read-only exploration tool call eligible for
/// Focus View grouping.
pub(super) fn is_read_only_tool(item: &Item) -> bool {
    matches!(
        item,
        Item::Tool {
            name,
            kind,
            result: Some(_),
            is_error: false,
            patch,
            substeps,
            ..
        } if patch.is_empty()
            && substeps.is_empty()
            && kind.resolve(name).is_read_only()
    )
}

/// Summarize a Focus View group of read-only tool calls (e.g. `Explored 3 files, 2 searches`).
pub(super) fn explore_summary(items: &[Item]) -> String {
    let (mut files, mut searches, mut fetches) = (0usize, 0usize, 0usize);
    for item in items {
        if let Item::Tool { name, kind, .. } = item {
            match kind.resolve(name) {
                ToolKind::Read => files += 1,
                ToolKind::Fetch => fetches += 1,
                ToolKind::Search => searches += 1,
                ToolKind::Edit
                | ToolKind::Write
                | ToolKind::Shell
                | ToolKind::Subagent
                | ToolKind::Ask
                | ToolKind::Plan
                | ToolKind::Other => {}
            }
        }
    }
    let mut parts = Vec::new();
    if files > 0 {
        parts.push(if files == 1 {
            "1 file".to_string()
        } else {
            format!("{files} files")
        });
    }
    if searches > 0 {
        parts.push(if searches == 1 {
            "1 search".to_string()
        } else {
            format!("{searches} searches")
        });
    }
    if fetches > 0 {
        parts.push(if fetches == 1 {
            "1 fetch".to_string()
        } else {
            format!("{fetches} fetches")
        });
    }
    if parts.is_empty() {
        format!("Explored {} calls", items.len())
    } else {
        format!("Explored {}", parts.join(", "))
    }
}

/// Focus View collapsed group of consecutive read-only tool calls.
pub(super) fn explore_group<'a>(
    pane: &'a TermScreen,
    base_idx: usize,
    group: &[Item],
    cache: &FeedRenderCache,
    agent_kind: AgentKind,
    keymap: &'a crate::keys_table::Keymap,
    input_blocked: bool,
) -> El<'a> {
    let first_id = group
        .first()
        .and_then(|i| match i {
            Item::Tool { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .unwrap_or("grp");
    let fold_id = format!("group-{first_id}");
    let open = pane.toggled.contains(&fold_id);

    let head = mouse_area(
        row![
            chevron(open),
            state_mark(SessionState::Done),
            t(explore_summary(group), fs(T_META), FG_2),
        ]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .on_press(Msg::Term(TermMsg::FeedFold(pane.session.clone(), fold_id)))
    .interaction(iced::mouse::Interaction::Pointer);

    if !open {
        return container(head)
            .padding([SP1 + SP_XS, SP2])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_M))
            .into();
    }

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
                false,
                keymap,
                input_blocked,
            )
        })
        .collect();
    column![
        container(head)
            .padding([SP1 + SP_XS, SP2])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_M)),
        container(Column::with_children(children).spacing(SP1))
            .padding(Padding::ZERO.left(SP3))
            .width(Length::Fill),
    ]
    .spacing(SP1)
    .width(Length::Fill)
    .into()
}
