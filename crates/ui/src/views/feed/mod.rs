//! The feed of a headless Claude / Agy session (`core::feed`): messages with real GFM Markdown
//! tables, syntax-highlighted code and Bash commands, unified/split diffs with real file line
//! numbers and intra-line word-diff, Focus View read-only tool grouping, collapsible thinking
//! traces, live static streaming phase, Plan Mode review cards, subagent progress, and a
//! VS Code-style multiline composer with `/` & `@` menus (Variant C: Claude Accent).

pub(crate) mod composer;
mod diff;
mod highlight;
mod markdown;

use super::*;
use crate::data::SessionState;
use components::{
    btn, chevron, icon, icon_btn_s, semi, state_mark, state_word_at, surface, t, wait_ring, Kind,
    ICON_COPY, ICON_EXTERNAL, ICON_SPARK, ICON_STOP, ICON_TERM,
};
use diff::{diff_from_tool, inline_diff, numbered_diff, tool_diff_card};
use highlight::{bash_spans, user_message_spans};
use iced::widget::text::Wrapping;
use iced::widget::{column, mouse_area, rich_text, scrollable, space, Column};
use iced::{Background, Border, Color, Padding};
use markdown::render_blocks;
use protoagent_core::feed::{Answer, Item, LivePhase, PatchHunk, PermissionState, SubStep};
use protoagent_ui_lib::feed_md;
use serde_json::Value;
use theme::{
    AGENT_CLAUDE, CANVAS, DEPTH, FG, FG_2, FG_3, LINE, LINE_2, MONO, MONO_SEMI, OVERLAY, RAISED,
    R_L, R_M, R_PILL, R_S, SANS_SEMI, SP1, SP2, SP3, SP4, SP_XS, TERM_ASK, T_BODY, T_CAP, T_META,
};

/// Lines of a tool's result or diff shown under its call; the rest is cut with a count.
const SHOWN: usize = 16;

/// Items drawn: the view is rebuilt every frame, so a long session shows its latest ones.
const DRAWN: usize = 200;

/// Lines of a tool call opened by hand.
const OPENED: usize = 500;

/// Comfortable centered reading column width (Variant C).
pub(super) const READ_WIDTH: f32 = 820.0;

/// A headless session's pane body.
pub(crate) fn feed_pane<'a>(
    pane: &'a TermScreen,
    busy: bool,
    caps: &protoagent_core::agent::AgentCaps,
) -> El<'a> {
    let feed = Arc::clone(&pane.shared.lock().unwrap().feed);
    let (items, facts, feed_cmds, feed_mcps, suggestion): (
        Vec<El>,
        _,
        Vec<String>,
        Vec<protoagent_core::feed::McpServer>,
        Option<String>,
    ) = {
        let mut f = feed.lock().unwrap();
        let (feed, md) = f.parts();
        let partial = (!feed.partial.is_empty())
            .then(|| render_blocks(&pane.session.node, &feed_md::parse(&feed.partial)));
        let live_line = (feed.partial.is_empty())
            .then(|| live_phase_line(&feed.live))
            .flatten();
        let queued: Vec<El> = (pane.queued.iter())
            .filter(|(q, at)| !echoed(&feed.items, q, *at))
            .map(|(q, _)| {
                let bubble = container(
                    column![
                        rich_text(user_message_spans(q))
                            .size(T_BODY)
                            .wrapping(Wrapping::Word),
                        t("queued", T_CAP, FG_3),
                    ]
                    .spacing(SP1),
                )
                .padding(Padding::from([SP2, SP3]))
                .width(Length::FillPortion(4))
                .style(|_| surface(RAISED, LINE, R_L));
                row![space::horizontal().width(Length::FillPortion(1)), bubble]
                    .width(Length::Fill)
                    .into()
            })
            .collect();
        let facts = (
            feed.model.clone(),
            feed.permission_mode.clone(),
            feed.context,
            feed.context_window,
        );
        let feed_cmds = feed.slash_commands.clone();
        let feed_mcps = feed.mcp_servers.clone();
        let suggestion = feed.prompt_suggestion.clone();
        let all = &feed.items;
        let skip = all.len().saturating_sub(DRAWN);
        let mut rendered: Vec<El> = Vec::with_capacity(all.len().saturating_sub(skip) + 4);
        if skip > 0 {
            rendered.push(t(format!("{skip} earlier items"), T_META, FG_3).into());
        }
        // Focus View: group runs of 2+ completed read-only tool calls into one scannable row.
        let mut i = skip;
        while i < all.len() {
            if is_read_only_tool(&all[i]) {
                let start = i;
                while i < all.len() && is_read_only_tool(&all[i]) {
                    i += 1;
                }
                if i - start >= 2 {
                    rendered.push(explore_group(pane, &all[start..i]));
                    continue;
                }
                i = start;
            }
            let el = match &all[i] {
                Item::Text { text } => {
                    let parsed = md.entry(i).or_insert_with(|| feed_md::parse(text));
                    assistant_text(pane, i, parsed, text)
                }
                other => item(pane, i, other, caps.control_requests),
            };
            rendered.push(el);
            i += 1;
        }
        rendered.extend(partial);
        rendered.extend(live_line);
        rendered.extend(queued);
        (rendered, facts, feed_cmds, feed_mcps, suggestion)
    };

    let feed_col = Column::with_children(items)
        .spacing(SP3)
        .width(Length::Fill);

    let framed_col = container(container(feed_col).max_width(READ_WIDTH))
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: SP4,
            right: SP4,
            bottom: SP3,
            left: SP4,
        });

    let list = scrollable(framed_col)
        .anchor_bottom()
        .height(Length::Fill)
        .width(Length::Fill);

    let mcps = if pane.mcp_servers.is_empty() {
        &feed_mcps
    } else {
        &pane.mcp_servers
    };
    let comp = composer::composer(
        pane,
        facts,
        &feed_cmds,
        mcps,
        suggestion.as_deref(),
        busy,
        caps.control_requests,
    );

    container(column![list, comp])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(CANVAS)),
            ..Default::default()
        })
        .into()
}

/// Static status line while a turn streams before text arrives (`SYSTEM.md` §9: no animations).
fn live_phase_line<'a>(phase: &LivePhase) -> Option<El<'a>> {
    let text = match phase {
        LivePhase::Idle => return None,
        LivePhase::Requesting => "Requesting…".to_string(),
        LivePhase::Compacting => "Compacting context…".to_string(),
        LivePhase::Thinking { tokens: 0 } => "Thinking…".to_string(),
        LivePhase::Thinking { tokens: n } => format!("Thinking · {} tokens", tokens(*n)),
        LivePhase::ToolInput { name } => format!("Preparing {name}…"),
    };
    Some(
        row![icon(ICON_SPARK, 12.0, FG_3), t(text, T_META, FG_3)]
            .spacing(SP1 + SP_XS)
            .align_y(Alignment::Center)
            .into(),
    )
}

/// Whether `item` is a completed, non-errored read-only exploration tool call eligible for
/// Focus View grouping.
fn is_read_only_tool(item: &Item) -> bool {
    matches!(
        item,
        Item::Tool {
            name,
            result: Some(_),
            is_error: false,
            patch,
            substeps,
            ..
        } if patch.is_empty()
            && substeps.is_empty()
            && matches!(
                name.as_str(),
                "Read"
                    | "Grep"
                    | "Glob"
                    | "LS"
                    | "WebSearch"
                    | "WebFetch"
                    | "read_file"
                    | "view_file"
                    | "grep_search"
                    | "find_by_name"
                    | "list_dir"
                    | "search_web"
                    | "read_url_content"
            )
    )
}

/// Summarize a Focus View group of read-only tool calls (e.g. `Explored 3 files, 2 searches`).
fn explore_summary(items: &[Item]) -> String {
    let (mut files, mut searches, mut fetches) = (0usize, 0usize, 0usize);
    for item in items {
        if let Item::Tool { name, .. } = item {
            match name.as_str() {
                "Read" | "LS" | "read_file" | "view_file" | "list_dir" => files += 1,
                "WebFetch" | "read_url_content" => fetches += 1,
                _ => searches += 1,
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
fn explore_group<'a>(pane: &'a TermScreen, group: &[Item]) -> El<'a> {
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
            t(explore_summary(group), T_META, FG_2),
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
        .map(|(k, i)| item(pane, k, i, false))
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

/// An assistant Markdown block with Copy and a read-only Select toggle (for mouse selection).
fn assistant_text<'a>(
    pane: &'a TermScreen,
    idx: usize,
    blocks: &[feed_md::MdBlock],
    raw: &str,
) -> El<'a> {
    let block_id = format!("text-{idx}");
    let key = &pane.session;
    let selecting = pane.selecting.get(&block_id);
    let body: El<'a> = if let Some(c) = selecting {
        let (k, bid) = (key.clone(), block_id.clone());
        readonly_editor(c, move |a| {
            Msg::Term(TermMsg::FeedSelectAction(k.clone(), bid.clone(), a))
        })
    } else {
        render_blocks(&pane.session.node, blocks)
    };
    let select_btn = match selecting {
        Some(_) => btn(
            "Done",
            Kind::Normal,
            true,
            None,
            Msg::Term(TermMsg::FeedSelectToggle(key.clone(), block_id, None)),
        ),
        None => btn(
            "Select",
            Kind::Quiet,
            true,
            None,
            Msg::Term(TermMsg::FeedSelectToggle(
                key.clone(),
                block_id,
                Some(raw.to_string()),
            )),
        ),
    };
    row![
        container(body).width(Length::Fill),
        row![
            select_btn,
            icon_btn_s(
                ICON_COPY,
                Kind::Quiet,
                Msg::Term(TermMsg::FeedCopy(raw.to_string())),
            ),
        ]
        .spacing(SP_XS)
        .align_y(Alignment::Center),
    ]
    .spacing(SP1)
    .align_y(Alignment::Start)
    .width(Length::Fill)
    .into()
}

/// Read-only selectable `text_editor` used when the user clicks `Select` on a feed block.
fn readonly_editor<'a>(
    content: &'a iced::widget::text_editor::Content,
    on_action: impl Fn(iced::widget::text_editor::Action) -> Msg + 'a,
) -> El<'a> {
    iced::widget::text_editor(content)
        .on_action(on_action)
        .font(MONO)
        .size(T_META)
        .height(Length::Shrink)
        .max_height(360)
        .padding(SP2)
        .style(|_, s| iced::widget::text_editor::Style {
            background: DEPTH.into(),
            border: components::edge(
                if matches!(s, iced::widget::text_editor::Status::Focused { .. }) {
                    theme::DECOR
                } else {
                    LINE_2
                },
                R_S,
            ),
            placeholder: FG_3,
            value: FG,
            selection: theme::PICKED,
        })
        .into()
}

/// Whether the agent took a message sent when the feed had `at` items: its echo came since.
pub(crate) fn echoed(items: &[Item], text: &str, at: usize) -> bool {
    (items.get(at..).into_iter().flatten())
        .any(|i| matches!(i, Item::User { text: t, .. } if t == text))
}

/// The models of an `initialize` reply, for the picker.
pub(crate) fn models(init: &Value) -> Vec<crate::workspace::ModelOpt> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    (init["models"].as_array().into_iter().flatten())
        .map(|m| {
            let mut effort_levels: Vec<String> = m["supportedEffortLevels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if effort_levels.is_empty() && m["supportsEffort"].as_bool().unwrap_or(false) {
                effort_levels = vec!["low".into(), "medium".into(), "high".into()];
            }
            crate::workspace::ModelOpt {
                value: s(&m["value"]),
                resolved: s(&m["resolvedModel"]),
                label: s(&m["displayName"]),
                effort_levels,
            }
        })
        .collect()
}

/// The slash commands of an `initialize` reply, for the `/` autocomplete menu.
pub(crate) fn commands(init: &Value) -> Vec<crate::workspace::SlashCmd> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    (init["commands"].as_array().into_iter().flatten())
        .filter_map(|c| {
            let name = s(&c["name"]).trim_start_matches('/').to_string();
            (!name.is_empty()).then(|| crate::workspace::SlashCmd {
                name,
                description: s(&c["description"]),
                argument_hint: s(&c["argumentHint"]),
            })
        })
        .collect()
}

/// A token count as people say it: 950, 17.8k, 1M.
pub(super) fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

fn item<'a>(pane: &'a TermScreen, idx: usize, item: &Item, controls: bool) -> El<'a> {
    match item {
        Item::User { text, uuid } => user(pane, text, uuid),
        Item::Text { text } => assistant_text(pane, idx, &feed_md::parse(text), text),
        Item::Thinking { text } => thinking(pane, idx, text),
        Item::Tool {
            id,
            name,
            input,
            result,
            is_error,
            patch,
            substeps,
        } => tool(
            pane,
            id,
            name,
            input,
            result.as_deref(),
            *is_error,
            patch,
            substeps,
            controls,
        ),
        Item::Permission {
            request_id,
            tool_name,
            input,
            suggestions,
            state,
            ..
        } => permission(pane, request_id, tool_name, input, suggestions, *state),
        Item::TurnEnd { cost_usd, error } => turn_end(*cost_usd, error.as_deref()),
        Item::Notice { text } => notice_line(text),
        Item::Unknown(raw) => t(raw.chars().take(200).collect::<String>(), T_CAP, FG_3)
            .font(MONO)
            .into(),
    }
}

/// Detect CLI-synthesized interruption messages so they render as quiet notices, not user cards.
fn is_interruption_notice(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("[Request interrupted by user") && t.ends_with(']')
}

fn notice_line<'a>(text: &str) -> El<'a> {
    let rule = || {
        container(space::horizontal())
            .height(1)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(LINE)),
                ..Default::default()
            })
    };
    row![rule(), t(text.to_string(), T_CAP, FG_3), rule()]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
}

fn turn_end<'a>(cost_usd: f64, error: Option<&str>) -> El<'a> {
    match error {
        Some(e) => {
            let s = if cost_usd > 0.0 {
                format!("turn failed: {e} · ${cost_usd:.4}")
            } else {
                format!("turn failed: {e}")
            };
            container(state_word_at(SessionState::Error, &s, T_CAP).wrapping(Wrapping::Word))
                .padding([SP_XS, SP2])
                .style(|_| surface(RAISED, LINE, R_S))
                .into()
        }
        None => {
            let rule = container(space::horizontal())
                .height(1)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(LINE)),
                    ..Default::default()
                });
            if cost_usd > 0.0 {
                row![rule, t(format!("${cost_usd:.4}"), T_CAP, FG_3).font(MONO)]
                    .spacing(SP2)
                    .align_y(Alignment::Center)
                    .width(Length::Fill)
                    .into()
            } else {
                rule.into()
            }
        }
    }
}

/// Collapsible thinking trace: one quiet line until expanded.
fn thinking<'a>(pane: &TermScreen, idx: usize, text: &str) -> El<'a> {
    let fold_id = format!("think-{idx}");
    let open = pane.toggled.contains(&fold_id);
    let lines_n = text.lines().count().max(1);
    let head = mouse_area(
        row![
            chevron(open),
            icon(ICON_SPARK, 12.0, FG_3),
            t("Thought", T_CAP, FG_3).font(SANS_SEMI),
            t(
                if lines_n == 1 {
                    "1 line".to_string()
                } else {
                    format!("{lines_n} lines")
                },
                T_CAP,
                FG_3,
            ),
        ]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center),
    )
    .on_press(Msg::Term(TermMsg::FeedFold(pane.session.clone(), fold_id)))
    .interaction(iced::mouse::Interaction::Pointer);

    if !open {
        return head.into();
    }
    let body = container(prose(text, T_META, FG_3))
        .padding(Padding::from([SP1, SP3]))
        .width(Length::Fill);
    let quoted = row![
        container(space::vertical())
            .width(2)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(LINE_2)),
                ..Default::default()
            }),
        body,
    ]
    .height(Length::Shrink);

    column![head, quoted].spacing(SP1).into()
}

/// A right-aligned user bubble (Variant C) with warm terracotta accent dot, Fork & Undo actions,
/// and highlighted `/commands` and `@files`.
fn user<'a>(pane: &TermScreen, text: &str, uuid: &str) -> El<'a> {
    if is_interruption_notice(text) {
        let clean = text.trim().trim_start_matches('[').trim_end_matches(']');
        return notice_line(clean);
    }

    let key = &pane.session;
    let msg_text = rich_text(user_message_spans(text))
        .size(T_BODY)
        .wrapping(Wrapping::Word)
        .width(Length::Fill);

    let mut body = row![msg_text].spacing(SP2).align_y(Alignment::Start);
    let asked = pane.rewind.as_ref().filter(|(u, _)| u == uuid);
    if !uuid.is_empty() && asked.is_none() {
        let fork = Msg::Session(crate::SessionMsg::ForkAt {
            session: key.clone(),
            at: uuid.to_string(),
        });
        let undo = Msg::Term(TermMsg::FeedRewind(key.clone(), uuid.to_string(), true));
        body = body.push(
            row![
                btn("Fork", Kind::Quiet, true, None, fork),
                btn("Undo", Kind::Quiet, true, None, undo),
            ]
            .spacing(SP_XS)
            .align_y(Alignment::Center),
        );
    }

    let mut col = column![body].spacing(SP2);
    if let Some((_, dry)) = asked {
        let cancel = btn(
            "Cancel",
            Kind::Normal,
            true,
            None,
            Msg::Term(TermMsg::FeedRewindCancel(key.clone())),
        );
        let line = match dry {
            None => row![t("checking what would change…", T_META, FG_3), cancel],
            Some(v) => {
                let files: Vec<&str> = (v["filesChanged"].as_array().into_iter().flatten())
                    .filter_map(Value::as_str)
                    .collect();
                if files.is_empty() || v["canRewind"] == false {
                    row![
                        t("no file changes to undo since here", T_META, FG_3),
                        cancel
                    ]
                } else {
                    let names: Vec<&str> = files
                        .iter()
                        .map(|f| f.rsplit('/').next().unwrap_or(f))
                        .collect();
                    let what = format!(
                        "restore {} file{} (+{} −{}): {}",
                        files.len(),
                        if files.len() == 1 { "" } else { "s" },
                        v["insertions"].as_u64().unwrap_or(0),
                        v["deletions"].as_u64().unwrap_or(0),
                        names.join(", ")
                    );
                    let go = Msg::Term(TermMsg::FeedRewind(key.clone(), uuid.to_string(), false));
                    row![
                        prose(&what, T_META, FG_2).width(Length::Fill),
                        btn("Restore", Kind::Danger, true, None, go),
                        cancel
                    ]
                }
            }
        };
        col = col.push(line.spacing(SP2).align_y(Alignment::Center));
    }

    let bubble = container(col)
        .padding(Padding::from([SP2 + SP_XS, SP3]))
        .width(Length::FillPortion(4))
        .style(|_| container::Style {
            background: Some(Background::Color(OVERLAY)),
            border: Border {
                color: LINE_2,
                width: 1.0,
                radius: R_L.into(),
            },
            ..Default::default()
        });

    row![
        space::horizontal().width(Length::FillPortion(1)),
        container(space::horizontal())
            .width(6)
            .height(6)
            .style(|_| container::Style {
                background: Some(Background::Color(AGENT_CLAUDE)),
                border: Border {
                    radius: R_PILL.into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        bubble,
    ]
    .spacing(SP2)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .into()
}

/// A tool call: Edit/MultiEdit/Write render as a rich Unified/Split diff card; Bash highlights
/// the shell command; Agent/Task shows aggregated substeps; others render as compact rows.
#[allow(clippy::too_many_arguments)]
fn tool<'a>(
    pane: &'a TermScreen,
    id: &str,
    name: &str,
    input: &Value,
    result: Option<&str>,
    is_error: bool,
    patch: &[PatchHunk],
    substeps: &[SubStep],
    controls: bool,
) -> El<'a> {
    let state = match (result, is_error) {
        (None, _) => SessionState::Running,
        (Some(_), true) => SessionState::Error,
        (Some(_), false) => SessionState::Done,
    };
    let usual = result.is_none() || is_error;
    let hand = pane.toggled.contains(id);
    let open = usual != hand;
    let shown = if hand { OPENED } else { SHOWN };
    let toggle_msg = Msg::Term(TermMsg::FeedFold(pane.session.clone(), id.to_string()));

    if !is_error {
        let diff = diff_from_tool(name, input, patch);
        if !diff.is_empty() {
            let path = input["file_path"].as_str().unwrap_or_default();
            let split = pane.split_diffs.contains(id);
            let split_msg = Msg::Term(TermMsg::FeedSplitDiff(pane.session.clone(), id.to_string()));
            let open_msg = (!path.is_empty()).then(|| {
                let target = if path.starts_with('/') || pane.project.path.is_empty() {
                    path.to_string()
                } else {
                    format!("{}/{}", pane.project.path.trim_end_matches('/'), path)
                };
                Msg::Files(crate::app::FilesMsg::Editor(
                    crate::app::EditorMsg::OpenOn {
                        node: pane.session.node.clone(),
                        path: target,
                    },
                ))
            });
            return tool_diff_card(
                state, name, path, &diff, shown, open, split, toggle_msg, split_msg, open_msg,
            );
        }
    }

    let is_bash = matches!(name, "Bash" | "run_command");
    let lines: Vec<&str> = result.unwrap_or_default().lines().collect();
    let total = lines.len();

    let summary_el: El<'a> = if is_bash {
        let cmd = summary(input);
        rich_text(bash_spans(&cmd))
            .size(T_META)
            .wrapping(Wrapping::Word)
            .into()
    } else {
        t(summary(input), T_META, FG_2)
            .font(MONO)
            .wrapping(Wrapping::Word)
            .into()
    };

    let mut head = row![chevron(open), state_mark(state)]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center);

    if is_bash {
        head = head.push(icon(ICON_TERM, 13.0, FG_3));
    }
    head = head
        .push(t(name.to_string(), T_META, FG).font(MONO_SEMI))
        .push(container(summary_el).width(Length::Fill));

    if !substeps.is_empty() {
        let last = substeps.last();
        let label = match last {
            Some(s) if !s.summary.is_empty() => format!(
                "{} step{} · {} {}",
                substeps.len(),
                if substeps.len() == 1 { "" } else { "s" },
                s.name,
                s.summary
            ),
            Some(s) => format!(
                "{} step{} · {}",
                substeps.len(),
                if substeps.len() == 1 { "" } else { "s" },
                s.name
            ),
            None => String::new(),
        };
        head = head.push(t(label, T_CAP, FG_3).font(MONO));
    } else if !open && total > 0 {
        let n = if total == 1 {
            "1 line".to_string()
        } else {
            format!("{total} lines")
        };
        head = head.push(t(n, T_CAP, FG_3).font(MONO));
    }

    let head = mouse_area(head)
        .on_press(toggle_msg)
        .interaction(iced::mouse::Interaction::Pointer);

    let is_running_subagent =
        controls && result.is_none() && matches!(name, "Agent" | "Task" | "invoke_subagent");
    let read_target = matches!(name, "Read" | "read_file" | "view_file")
        .then(|| {
            input["file_path"]
                .as_str()
                .or_else(|| input["path"].as_str())
                .or_else(|| input["AbsolutePath"].as_str())
                .unwrap_or_default()
        })
        .filter(|p| !p.is_empty())
        .map(|p| {
            if p.starts_with('/') || pane.project.path.is_empty() {
                p.to_string()
            } else {
                format!("{}/{}", pane.project.path.trim_end_matches('/'), p)
            }
        });
    let inline_image = read_target.as_ref().filter(|p| {
        is_image_path(p) && pane.session.node.is_local() && std::path::Path::new(p).is_file()
    });
    let open_btn: Option<El<'a>> = read_target.as_ref().map(|target| {
        icon_btn_s(
            ICON_EXTERNAL,
            Kind::Quiet,
            Msg::Files(crate::app::FilesMsg::Editor(
                crate::app::EditorMsg::OpenOn {
                    node: pane.session.node.clone(),
                    path: target.clone(),
                },
            )),
        )
        .into()
    });

    let head_el: El<'a> = if is_running_subagent || open_btn.is_some() {
        let mut r = row![container(head).width(Length::Fill)]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if let Some(btn) = open_btn {
            r = r.push(btn);
        }
        if is_running_subagent {
            let stop_btn: El<'a> = if pane.stopping_tasks.contains(id) {
                t("stopping…", T_CAP, FG_3).into()
            } else {
                icon_btn_s(
                    ICON_STOP,
                    Kind::Quiet,
                    Msg::Term(TermMsg::FeedStopTask(pane.session.clone(), id.to_string())),
                )
                .into()
            };
            r = r.push(stop_btn);
        }
        r.into()
    } else {
        head.into()
    };

    let has_body = !lines.is_empty() || !substeps.is_empty() || inline_image.is_some();
    if !open || !has_body {
        return container(head_el)
            .padding([SP1 + SP_XS, SP2])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_M))
            .into();
    }

    let body_state = if is_error {
        SessionState::Error
    } else {
        SessionState::Done
    };
    let mut body: Vec<El<'a>> = Vec::new();
    if let Some(img_path) = inline_image {
        let img = iced::widget::image(iced::widget::image::Handle::from_path(img_path))
            .content_fit(iced::ContentFit::ScaleDown)
            .width(Length::Shrink);
        body.push(
            container(img)
                .max_height(320)
                .padding([SP1, 0.0])
                .into(),
        );
    }
    for s in substeps.iter().take(shown) {
        let mut r = row![
            t("↳".to_string(), T_CAP, FG_3),
            t(s.name.clone(), T_CAP, FG_2).font(MONO_SEMI),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center);
        if !s.summary.is_empty() {
            r = r.push(t(s.summary.clone(), T_CAP, FG_3).font(MONO));
        }
        body.push(r.into());
    }

    let out_id = format!("out-{id}");
    let key = &pane.session;
    let selecting = pane.selecting.get(&out_id);
    if let Some(c) = selecting {
        let (k, bid) = (key.clone(), out_id.clone());
        body.push(readonly_editor(c, move |a| {
            Msg::Term(TermMsg::FeedSelectAction(k.clone(), bid.clone(), a))
        }));
    } else {
        for l in lines.iter().take(shown) {
            body.push(
                state_word_at(body_state, l, T_META)
                    .font(MONO)
                    .wrapping(Wrapping::Word)
                    .into(),
            );
        }
        if total > shown {
            body.push(t(format!("… {} more lines", total - shown), T_CAP, FG_3).into());
        }
    }

    let copy_out = result.unwrap_or_default().to_string();
    let select_btn = (!copy_out.is_empty()).then(|| match selecting {
        Some(_) => btn(
            "Done",
            Kind::Normal,
            true,
            None,
            Msg::Term(TermMsg::FeedSelectToggle(key.clone(), out_id, None)),
        ),
        None => btn(
            "Select",
            Kind::Quiet,
            true,
            None,
            Msg::Term(TermMsg::FeedSelectToggle(
                key.clone(),
                out_id,
                Some(copy_out.clone()),
            )),
        ),
    });

    let divider = container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        });

    let mut head_bar = row![head_el].spacing(SP1).align_y(Alignment::Center);
    if let Some(sb) = select_btn {
        head_bar = head_bar.push(sb);
    }
    if !copy_out.is_empty() {
        head_bar = head_bar.push(icon_btn_s(
            ICON_COPY,
            Kind::Quiet,
            Msg::Term(TermMsg::FeedCopy(copy_out)),
        ));
    }

    container(column![
        container(head_bar)
            .padding([SP1 + SP_XS, SP2])
            .width(Length::Fill),
        divider,
        container(Column::with_children(body).spacing(1.0))
            .padding([SP2, SP3])
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(DEPTH)),
                ..Default::default()
            }),
    ])
    .width(Length::Fill)
    .clip(true)
    .style(|_| surface(RAISED, LINE, R_M))
    .into()
}

/// Text that wraps at word boundaries.
fn prose<'a>(s: &str, size: f32, color: Color) -> iced::widget::Text<'a> {
    t(s.to_string(), size, color)
        .line_height(1.45)
        .wrapping(Wrapping::Word)
}

/// The argument that tells calls of one tool apart.
fn summary(input: &Value) -> String {
    ["file_path", "command", "pattern", "url", "description"]
        .iter()
        .find_map(|k| input[k].as_str())
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
}

/// A permission question: what the tool would do (Plan Mode Markdown card for `ExitPlanMode`,
/// inline diff for file edits, highlighted command for Bash), and the action buttons.
fn permission<'a>(
    pane: &'a TermScreen,
    request_id: &str,
    tool_name: &str,
    input: &Value,
    suggestions: &Value,
    state: PermissionState,
) -> El<'a> {
    let state_line = match state {
        PermissionState::Pending => None,
        PermissionState::Resolved => Some("answered"),
        PermissionState::Cancelled => Some("cancelled"),
    };
    let is_plan = tool_name == "ExitPlanMode";
    let head = state_word_at(
        SessionState::Waiting,
        &if tool_name == "AskUserQuestion" {
            "Claude asks".to_string()
        } else if is_plan {
            "Plan ready for review".to_string()
        } else {
            format!("Allow {tool_name}?")
        },
        T_BODY,
    )
    .wrapping(Wrapping::Word);
    let state_line = state_line.or(pane.answered.contains(request_id).then_some("sending"));
    let key = &pane.session;
    if let Some(word) = state_line {
        return t(
            format!("{word}: {tool_name} {}", summary(input)),
            T_CAP,
            FG_3,
        )
        .font(MONO)
        .into();
    }

    let target = summary(input);
    let mut head_row = row![head].spacing(SP2).align_y(Alignment::Center);
    if tool_name != "AskUserQuestion" && !is_plan && !target.is_empty() {
        head_row = head_row.push(if tool_name == "Bash" {
            El::from(
                rich_text(bash_spans(&target))
                    .size(T_META)
                    .wrapping(Wrapping::Word),
            )
        } else {
            t(target, T_META, FG_2).font(MONO).into()
        });
    }

    let mut col = column![head_row].spacing(SP2);
    let edit_msg = |text: Option<String>| {
        Msg::Term(TermMsg::FeedEdit(key.clone(), request_id.to_string(), text))
    };
    let answer = |response: Answer| {
        Msg::Term(TermMsg::FeedAnswer(
            key.clone(),
            request_id.to_string(),
            response,
        ))
    };
    let field = editable(tool_name);
    let editing = pane.editing.get(request_id);
    let mut input = input.clone();
    if let (Some(f), Some(c)) = (field, editing) {
        input[f] = Value::String(c.text());
    }

    if editing.is_none() {
        if is_plan {
            let plan_text = input["plan"].as_str().unwrap_or_default();
            if !plan_text.is_empty() {
                let parsed = feed_md::parse(plan_text);
                col = col.push(
                    container(render_blocks(&pane.session.node, &parsed))
                        .padding(SP3)
                        .width(Length::Fill)
                        .style(|_| surface(DEPTH, LINE, R_M)),
                );
            }
        } else {
            let diff = numbered_diff(tool_name, &input);
            if !diff.is_empty() {
                let path = input["file_path"].as_str().unwrap_or_default();
                col = col.push(inline_diff(path, &diff, SHOWN));
            }
        }
    }

    let mut ready = true;
    if tool_name == "AskUserQuestion" {
        let picks = pane.picks.get(request_id);
        let mut answers = serde_json::Map::new();
        for q in input["questions"].as_array().into_iter().flatten() {
            let question = q["question"].as_str().unwrap_or_default();
            let multi = q["multiSelect"].as_bool().unwrap_or(false);
            let chosen = picks
                .and_then(|p| p.get(question))
                .filter(|c| !c.is_empty());
            let mut opts = row![].spacing(SP2).align_y(Alignment::Center);
            for o in q["options"].as_array().into_iter().flatten() {
                let label = o["label"].as_str().unwrap_or_default();
                let on = chosen.is_some_and(|c| c.iter().any(|l| l == label));
                let kind = if on { Kind::Primary } else { Kind::Normal };
                let pick = Msg::Term(TermMsg::FeedPick(
                    key.clone(),
                    request_id.to_string(),
                    question.to_string(),
                    label.to_string(),
                    multi,
                ));
                opts = opts.push(btn(label, kind, true, None, pick));
            }
            col = col
                .push(semi(question.to_string(), T_BODY, FG).wrapping(Wrapping::Word))
                .push(opts);
            match chosen {
                Some(c) => {
                    answers.insert(question.to_string(), Value::String(c.join(", ")));
                }
                None => ready = false,
            }
        }
        input["answers"] = Value::Object(answers);
    }

    let allow = Answer::Allow {
        input: input.clone(),
        save: None,
    };
    let saved = saves(suggestions);
    let mut buttons = row![].spacing(SP2).align_y(Alignment::Center);
    if is_plan {
        if !saved.is_empty() {
            let accept_edits = match allow.clone() {
                Answer::Allow { input, .. } => Answer::Allow {
                    input,
                    save: Some(suggestions.clone()),
                },
                deny => deny,
            };
            buttons = buttons
                .push(btn(
                    "Approve & accept edits",
                    Kind::Primary,
                    true,
                    None,
                    answer(accept_edits),
                ))
                .push(btn(
                    "Approve (manual)",
                    Kind::Normal,
                    true,
                    None,
                    answer(allow.clone()),
                ));
        } else {
            buttons = buttons.push(btn(
                "Approve plan",
                Kind::Primary,
                true,
                None,
                answer(allow.clone()),
            ));
        }
    } else {
        if ready {
            let label = if tool_name == "AskUserQuestion" {
                "Answer"
            } else {
                "Allow"
            };
            buttons = buttons.push(btn(label, Kind::Primary, true, None, answer(allow.clone())));
        }
        if !saved.is_empty() {
            let always = match allow {
                Answer::Allow { input, .. } => Answer::Allow {
                    input,
                    save: Some(suggestions.clone()),
                },
                deny => deny,
            };
            buttons = buttons.push(btn("Always", Kind::Normal, true, None, answer(always)));
        }
    }
    if let Some(f) = field {
        let edit_label = if is_plan { "Edit plan" } else { "Edit" };
        let edit = match editing {
            Some(_) => btn("Discard edit", Kind::Normal, true, None, edit_msg(None)),
            None => {
                let text = input[f].as_str().unwrap_or_default().to_string();
                btn(edit_label, Kind::Normal, true, None, edit_msg(Some(text)))
            }
        };
        buttons = buttons.push(edit);
    }
    let has_draft = !pane.draft.trim().is_empty() || !pane.draft_editor.text().trim().is_empty();
    let deny = if !has_draft {
        answer(Answer::deny(""))
    } else {
        Msg::Term(TermMsg::FeedDenyWith(key.clone(), request_id.to_string()))
    };
    let label = match (is_plan, has_draft) {
        (true, false) => "Keep planning",
        (true, true) => "Revise with note",
        (false, false) => "Deny",
        (false, true) => "Deny, tell Claude",
    };
    buttons = buttons.push(btn(label, Kind::Danger, true, None, deny));
    let stop = Answer::stop();
    buttons = buttons.push(btn("Stop", Kind::Normal, true, None, answer(stop)));
    if let Some(c) = editing {
        let (key, rid) = (key.clone(), request_id.to_string());
        let editor = iced::widget::text_editor(c)
            .on_action(move |a| Msg::Term(TermMsg::FeedEditAction(key.clone(), rid.clone(), a)))
            .font(MONO)
            .size(T_META)
            .height(Length::Shrink)
            .max_height(320)
            .padding(SP2)
            .style(|_, s| iced::widget::text_editor::Style {
                background: DEPTH.into(),
                border: components::edge(
                    if matches!(s, iced::widget::text_editor::Status::Focused { .. }) {
                        theme::DECOR
                    } else {
                        LINE_2
                    },
                    R_S,
                ),
                placeholder: FG_3,
                value: FG,
                selection: LINE_2,
            });
        col = col.push(editor);
    }
    col = col.push(buttons);
    if !saved.is_empty() && !is_plan {
        col = col.push(t(format!("Always saves: {saved}"), T_CAP, FG_3));
    }
    container(col)
        .padding(SP3)
        .width(Length::Fill)
        .style(|_| {
            surface(
                TERM_ASK,
                wait_ring(SessionState::Waiting).unwrap_or(LINE),
                R_L,
            )
        })
        .into()
}

fn editable(tool: &str) -> Option<&'static str> {
    match tool {
        "Edit" => Some("new_string"),
        "Write" => Some("content"),
        "NotebookEdit" => Some("new_source"),
        "ExitPlanMode" => Some("plan"),
        _ => None,
    }
}

/// What the CLI's permission suggestions save, in words: rules with where they go, or a mode.
pub(super) fn saves(suggestions: &Value) -> String {
    let mut out = Vec::new();
    for s in suggestions.as_array().into_iter().flatten() {
        let dest = s["destination"].as_str().unwrap_or_default();
        match s["type"].as_str() {
            Some("addRules") => {
                for r in s["rules"].as_array().into_iter().flatten() {
                    let tool = r["toolName"].as_str().unwrap_or_default();
                    out.push(match r["ruleContent"].as_str() {
                        Some(c) => format!("rule {tool}({c}) → {dest}"),
                        None => format!("rule {tool} → {dest}"),
                    });
                }
            }
            Some("setMode") => {
                let mode = s["mode"].as_str().unwrap_or_default();
                out.push(format!("mode {mode} → {dest}"));
            }
            Some(other) => out.push(format!("{other} → {dest}")),
            None => {}
        }
    }
    out.join("; ")
}

fn is_image_path(path: &str) -> bool {
    let ext = path
        .rsplit('.')
        .next()
        .filter(|e| *e != path)
        .unwrap_or_default();
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explore_summary_groups_files_searches_and_fetches() {
        let mk = |name: &str| Item::Tool {
            id: "t".into(),
            name: name.into(),
            input: serde_json::json!({}),
            result: Some("ok".into()),
            is_error: false,
            patch: Vec::new(),
            substeps: Vec::new(),
        };
        let items = [mk("Read"), mk("Read"), mk("Grep"), mk("WebFetch")];
        assert!(items.iter().all(is_read_only_tool));
        assert_eq!(
            explore_summary(&items),
            "Explored 2 files, 1 search, 1 fetch"
        );
        assert!(!is_read_only_tool(&mk("Edit")));
        assert!(!is_read_only_tool(&mk("Bash")));
    }

    #[test]
    fn a_queued_message_is_taken_by_its_echo() {
        let user = |s: &str| Item::User {
            text: s.into(),
            uuid: String::new(),
        };
        let items = [user("hi"), user("go")];
        assert!(echoed(&items, "go", 1));
        assert!(
            !echoed(&items, "hi", 1),
            "an earlier same text is not its echo"
        );
        assert!(!echoed(&items, "go", 2));
    }

    #[test]
    fn token_counts_read_as_people_say_them() {
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(17_800), "17.8k");
        assert_eq!(tokens(200_000), "200k");
        assert_eq!(tokens(1_000_000), "1M");
    }

    #[test]
    fn models_and_commands_come_from_initialize() {
        let init = serde_json::json!({
            "models": [{"value": "sonnet", "resolvedModel": "claude-sonnet-5-5",
                "displayName": "Sonnet 5.5", "description": "x",
                "supportsEffort": true, "supportedEffortLevels": ["low", "medium", "high", "max"]}],
            "commands": [{"name": "/review", "description": "Review PR", "argumentHint": "[pr]"}]
        });
        let m = models(&init);
        assert_eq!(
            (
                m[0].value.as_str(),
                m[0].resolved.as_str(),
                m[0].label.as_str()
            ),
            ("sonnet", "claude-sonnet-5-5", "Sonnet 5.5")
        );
        assert_eq!(m[0].effort_levels, vec!["low", "medium", "high", "max"]);
        let c = commands(&init);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "review");
        assert_eq!(c[0].description, "Review PR");
        assert_eq!(c[0].argument_hint, "[pr]");
    }

    #[test]
    fn suggestions_say_what_they_save() {
        let s = serde_json::json!([
            {"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "rm x"}],
             "behavior": "allow", "destination": "localSettings"},
            {"type": "setMode", "mode": "acceptEdits", "destination": "session"},
        ]);
        assert_eq!(
            super::saves(&s),
            "rule Bash(rm x) → localSettings; mode acceptEdits → session"
        );
        assert_eq!(super::saves(&serde_json::Value::Null), "");
    }
}
