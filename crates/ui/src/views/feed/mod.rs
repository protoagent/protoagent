//! The feed of a headless Claude / Agy session (`core::feed`): messages with real GFM Markdown
//! tables, syntax-highlighted code and Bash commands, unified/split diffs with real file line
//! numbers and intra-line word-diff, Focus View read-only tool grouping, collapsible thinking
//! traces, live static streaming phase, Plan Mode review cards, subagent progress, and a
//! VS Code-style multiline composer with `/` & `@` menus (Variant C: Claude Accent).

mod explore;
mod init;
mod items;
mod permission;
mod tool;
use explore::*;
pub(crate) use init::*;
use items::*;
use permission::*;
use tool::*;

pub(crate) mod composer;
pub(crate) mod selectable;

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

thread_local! {
    /// (text zoom, column width) of the feed being drawn, from `Prefs` (set by `feed_pane`)
    static LOOK: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((1.0, 820.0)) };
}

/// A feed text size, scaled by the feed font setting.
pub(super) fn fs(px: f32) -> f32 {
    px * LOOK.with(|l| l.get().0)
}

/// The centered reading column width; `f32::INFINITY` when the setting is "full width".
pub(super) fn read_width() -> f32 {
    LOOK.with(|l| l.get().1)
}

/// A headless session's pane body.
pub(crate) fn feed_pane<'a>(
    pane: &'a TermScreen,
    busy: bool,
    caps: &protoagent_core::agent::AgentCaps,
    font: f32,
    width: f32,
) -> El<'a> {
    // every feed text size scales with the body size (`Prefs::feed_font`); width 0 is the pane
    let width = if width > 0.0 { width } else { f32::INFINITY };
    LOOK.with(|l| l.set((font / theme::T_BODY, width)));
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
                            .size(fs(T_BODY))
                            .wrapping(Wrapping::Word),
                        t("queued", fs(T_CAP), FG_3),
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
            rendered.push(t(format!("{skip} earlier items"), fs(T_META), FG_3).into());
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

    let framed_col = container(container(feed_col).max_width(read_width()))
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
        row![icon(ICON_SPARK, 12.0, FG_3), t(text, fs(T_META), FG_3)]
            .spacing(SP1 + SP_XS)
            .align_y(Alignment::Center)
            .into(),
    )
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
        .size(fs(T_META))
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

/// A token count as people say it: 950, 17.8k, 1M.
pub(super) fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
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
