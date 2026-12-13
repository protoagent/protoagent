//! The feed of a headless Claude session (`core::feed`): messages, tool calls with their
//! diffs, permission questions with answer buttons, and an input line for the next message.

use super::*;
use crate::data::SessionState;
use components::{btn, chevron, state_mark, state_word_at, surface, t, wait_ring, Kind};
use iced::widget::text::Wrapping;
use iced::widget::{markdown, mouse_area, pick_list, rich_text, scrollable, text_input};
use protoagent_core::feed::{diff_lines, Answer, Item, PermissionState};
use serde_json::{json, Value};
use theme::{
    FG, FG_2, FG_3, LINE, MONO, NEG, POS, RAISED, R_L, R_S, SP1, SP2, SP3, TERM_ASK, T_BODY,
    T_HEAD, T_META, T_PAGE, T_TITLE,
};

/// Lines of a tool's result or diff shown under its call; the rest is cut with a count.
const SHOWN: usize = 12;

/// Items drawn: the view is rebuilt every frame, so a long session shows its latest ones.
const DRAWN: usize = 200;

/// Lines of a tool call opened by hand.
const OPENED: usize = 500;

/// A headless Claude session's pane body.
/// `busy`: the turn runs or waits on a question, so Stop is offered.
/// `caps`: what the session's agent offers; Stop and the model and mode pickers need its
/// control requests.
pub(crate) fn feed_pane<'a>(
    pane: &'a TermScreen,
    busy: bool,
    caps: &protoagent_core::agent::AgentCaps,
) -> El<'a> {
    let key = &pane.session;
    let feed = Arc::clone(&pane.shared.lock().unwrap().feed);
    let (items, facts): (Vec<El>, _) = {
        let mut f = feed.lock().unwrap();
        let (feed, md) = f.parts();
        let partial =
            (!feed.partial.is_empty()).then(|| blocks(&key.node, &md_items(&feed.partial)));
        let queued: Vec<El> = (pane.queued.iter())
            .filter(|(q, at)| !echoed(&feed.items, q, *at))
            .map(|(q, _)| {
                container(
                    iced::widget::column![prose(q, T_BODY, FG_2), t("queued", T_META, FG_3)]
                        .spacing(SP1),
                )
                .padding(SP2)
                .width(Length::Fill)
                .style(|_| surface(RAISED, LINE, R_L))
                .into()
            })
            .collect();
        let facts = (
            feed.model.clone(),
            feed.permission_mode.clone(),
            feed.context,
            feed.context_window,
        );
        let all = &feed.items;
        let skip = all.len().saturating_sub(DRAWN);
        let earlier = (skip > 0).then(|| t(format!("{skip} earlier items"), T_META, FG_3).into());
        (
            (earlier.into_iter())
                .chain(all.iter().enumerate().skip(skip).map(|(n, i)| match i {
                    Item::Text { text } => {
                        let parsed = md.entry(n).or_insert_with(|| md_items(text));
                        blocks(&key.node, parsed)
                    }
                    _ => item(pane, i),
                }))
                .chain(partial)
                .chain(queued)
                .collect::<Vec<El>>(),
            facts,
        )
    };
    let list = scrollable(
        Column::with_children(items)
            .spacing(SP3)
            .padding(SP3)
            .width(Length::Fill),
    )
    .anchor_bottom()
    .height(Length::Fill);
    let send = Msg::Term(TermMsg::FeedSend(key.clone()));
    let input = row![
        text_input("Message Claude…", &pane.draft)
            .on_input(|s| Msg::Term(TermMsg::FeedDraft(key.clone(), s)))
            .on_submit(send.clone())
            .size(T_BODY)
            .padding(SP2),
        btn("Send", Kind::Primary, true, None, send),
    ]
    .push((busy && caps.control_requests).then(|| {
        let stop = Msg::Term(TermMsg::FeedStop(key.clone()));
        let label = if pane.stopping { "Stopping…" } else { "Stop" };
        btn(label, Kind::Normal, true, None, stop)
    }))
    .spacing(SP2)
    .padding(SP2)
    .align_y(Alignment::Center);
    iced::widget::column![list, header(pane, facts, caps.control_requests), input].into()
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
        .map(|m| crate::workspace::ModelOpt {
            value: s(&m["value"]),
            resolved: s(&m["resolvedModel"]),
            label: s(&m["displayName"]),
        })
        .collect()
}

/// Permission modes the picker offers; `bypassPermissions` needs a launch flag.
const MODES: [&str; 3] = ["default", "acceptEdits", "plan"];

/// The session's model and permission mode (pickers) and how full its context is.
fn header<'a>(
    pane: &TermScreen,
    (model, mode, used, window): (String, String, u64, u64),
    controls: bool,
) -> El<'a> {
    let key = &pane.session;
    let current = pane.model.clone().unwrap_or(model);
    let selected = (pane.models.iter())
        .find(|m| m.resolved == current || m.value == current)
        .cloned()
        .or_else(|| {
            (!current.is_empty()).then(|| crate::workspace::ModelOpt {
                value: current.clone(),
                resolved: current.clone(),
                label: current.clone(),
            })
        });
    let set_model = {
        let key = key.clone();
        move |m: crate::workspace::ModelOpt| {
            let r = json!({"subtype": "set_model", "model": m.value});
            Msg::Term(TermMsg::FeedControl(key.clone(), r))
        }
    };
    let models = pick_list(pane.models.clone(), selected, set_model)
        .placeholder("model")
        .on_open(Msg::Term(TermMsg::FeedModels(key.clone())))
        .width(200)
        .text_size(T_META)
        .padding([2.0, SP2])
        .style(|_, s| components::picker_style(s));
    let mode = pane.mode.clone().unwrap_or(mode);
    let set_mode = {
        let key = key.clone();
        move |m: String| {
            let r = json!({"subtype": "set_permission_mode", "mode": m});
            Msg::Term(TermMsg::FeedControl(key.clone(), r))
        }
    };
    let modes = pick_list(
        MODES.map(String::from).to_vec(),
        Some(mode).filter(|m| !m.is_empty()),
        set_mode,
    )
    .placeholder("mode")
    .text_size(T_META)
    .padding([2.0, SP2])
    .style(|_, s| components::picker_style(s));
    let context = (window > 0).then(|| {
        let pct = used * 100 / window;
        t(
            format!("context {} / {} · {pct}%", tokens(used), tokens(window)),
            T_META,
            FG_3,
        )
    });
    let pickers = controls.then(|| row![models, modes].spacing(SP2));
    row![]
        .push(pickers)
        .push(space::horizontal())
        .push(context)
        .spacing(SP2)
        .padding([0.0, SP2])
        .align_y(Alignment::Center)
        .into()
}

/// A token count as people say it: 950, 17.8k, 1M.
fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

fn item<'a>(pane: &'a TermScreen, item: &Item) -> El<'a> {
    match item {
        Item::User { text, uuid } => user(pane, text, uuid),
        Item::Text { text } => blocks(&pane.session.node, &md_items(text)),
        Item::Thinking { text } => prose(text, T_META, FG_3).into(),
        Item::Tool {
            id,
            name,
            input,
            result,
            is_error,
        } => container(tool(pane, id, name, input, result.as_deref(), *is_error))
            .padding(SP2)
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_S))
            .into(),
        Item::Permission {
            request_id,
            tool_name,
            input,
            suggestions,
            state,
            ..
        } => permission(pane, request_id, tool_name, input, suggestions, *state),
        Item::TurnEnd { cost_usd, error } => {
            let (s, state) = match error {
                Some(e) => (
                    format!("turn failed: {e} · ${cost_usd:.4}"),
                    SessionState::Error,
                ),
                None => (format!("${cost_usd:.4}"), SessionState::Done),
            };
            container(state_word_at(state, &s, T_META).wrapping(Wrapping::Word))
                .padding([2.0, 6.0])
                .style(|_| surface(RAISED, LINE, R_S))
                .into()
        }
        Item::Notice { text } => t(text.clone(), T_META, FG_3).into(),
        Item::Unknown(raw) => t(raw.chars().take(200).collect::<String>(), T_META, FG_3).into(),
    }
}

/// A user message, with Fork (a new session up to it) and "Undo files" back to before it: the CLI's dry run says what would
/// be restored, and only a confirm restores it.
fn user<'a>(pane: &TermScreen, text: &str, uuid: &str) -> El<'a> {
    let key = &pane.session;
    let mut body = row![prose(text, T_BODY, FG).width(Length::Fill)]
        .spacing(SP2)
        .align_y(Alignment::Start);
    let asked = pane.rewind.as_ref().filter(|(u, _)| u == uuid);
    if !uuid.is_empty() && asked.is_none() {
        // a new session that keeps the conversation up to this message, it included
        let fork = Msg::Session(crate::SessionMsg::ForkAt {
            session: key.clone(),
            at: uuid.to_string(),
        });
        body = body.push(btn("Fork", Kind::Quiet, true, None, fork));
        let undo = Msg::Term(TermMsg::FeedRewind(key.clone(), uuid.to_string(), true));
        body = body.push(btn("Undo files", Kind::Quiet, true, None, undo));
    }
    let mut col = iced::widget::column![body].spacing(SP2);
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
                        "restore {} (+{} −{}): {}",
                        protoagent_ui_lib::components::count(files.len(), "file", "files"),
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
    container(col)
        .padding(SP2)
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE, R_L))
        .into()
}

/// A tool call: its name and main argument, then its diff or result. A call that went well
/// shows one line until opened; a running or failed one is open, cut to `SHOWN` lines.
fn tool<'a>(
    pane: &TermScreen,
    id: &str,
    name: &str,
    input: &Value,
    result: Option<&str>,
    is_error: bool,
) -> El<'a> {
    let state = match (result, is_error) {
        (None, _) => SessionState::Running,
        (Some(_), true) => SessionState::Error,
        (Some(_), false) => SessionState::Done,
    };
    // a running call may wait for an answer on its diff; a failed one says why
    let usual = result.is_none() || is_error;
    let hand = pane.toggled.contains(id);
    let open = usual != hand;
    // opened by hand: the whole of it, within what a frame can draw
    let shown = if hand { OPENED } else { SHOWN };
    // a refused or failed call changed nothing: its error, not its diff
    let diff = if is_error {
        Vec::new()
    } else {
        diff_lines(name, input)
    };
    let mut body: Vec<El> = diff
        .iter()
        .take(shown)
        .map(|(sign, l)| {
            let c = match sign {
                '+' => POS,
                '-' => NEG,
                _ => FG_3,
            };
            t(format!("{sign} {l}"), T_META, c).font(MONO).into()
        })
        .collect();
    let mut total = diff.len();
    // a file tool's diff says what happened; its result text only on failure
    if diff.is_empty() {
        let lines: Vec<&str> = result.unwrap_or_default().lines().collect();
        let state = if is_error {
            SessionState::Error
        } else {
            SessionState::Done
        };
        body.extend(
            (lines.iter().take(shown)).map(|l| state_word_at(state, l, T_META).font(MONO).into()),
        );
        total = total.max(lines.len());
    }
    if total > shown {
        body.push(t(format!("… {} more lines", total - shown), T_META, FG_3).into());
    }
    let mut head = row![
        chevron(open),
        state_mark(state),
        t(name.to_string(), T_META, FG).font(theme::MONO_SEMI),
        t(summary(input), T_META, FG_2).font(MONO),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    if !open && total > 0 {
        let n = if total == 1 {
            "1 line".into()
        } else {
            format!("{total} lines")
        };
        head = head.push(t(n, T_META, FG_3));
    }
    let key = pane.session.clone();
    let head = mouse_area(head)
        .on_press(Msg::Term(TermMsg::FeedFold(key, id.to_string())))
        .interaction(iced::mouse::Interaction::Pointer);
    if !open {
        return head.into();
    }
    iced::widget::column![head, Column::with_children(body).padding([0.0, SP3])]
        .spacing(SP1)
        .into()
}

/// The look of the assistant's Markdown: the house fonts and colors.
fn md_style() -> markdown::Style {
    markdown::Style {
        font: theme::SANS,
        inline_code_highlight: markdown::Highlight {
            background: RAISED.into(),
            border: iced::border::rounded(R_S),
        },
        inline_code_padding: Padding::from([0.0, 3.0]),
        inline_code_color: FG,
        inline_code_font: MONO,
        code_block_font: MONO,
        link_color: theme::RUN,
    }
}

/// Markdown's spans with `**strong**` in the loaded Geist SemiBold: iced asks for Bold, a face
/// the UI does not load, and each OS then substitutes a system font of its own.
fn spans(
    text: &markdown::Text,
    style: markdown::Style,
) -> Vec<iced::widget::text::Span<'static, markdown::Uri>> {
    text.spans(style)
        .iter()
        .cloned()
        .map(|mut s| {
            if let Some(f) = s.font.as_mut().filter(|f| f.family == theme::SANS.family) {
                if f.weight == iced::font::Weight::Bold {
                    f.weight = iced::font::Weight::Semibold;
                }
            }
            s
        })
        .collect()
}

/// The assistant's Markdown as house widgets. Built from `markdown::Item`s rather than with
/// `markdown::view`, which borrows the items: here they sit behind the feed's lock.
fn blocks<'a>(node: &crate::NodeId, items: &[markdown::Item]) -> El<'a> {
    Column::with_children(items.iter().map(|i| block(node, i)))
        .spacing(SP2)
        .width(Length::Fill)
        .into()
}

fn block<'a>(node: &crate::NodeId, item: &markdown::Item) -> El<'a> {
    let style = md_style();
    let rich = |text: &markdown::Text, size: f32| {
        let node = node.clone();
        rich_text(spans(text, style))
            .size(size)
            .color(FG)
            .wrapping(Wrapping::Word)
            .on_link_click(move |url: markdown::Uri| Msg::Window(WindowMsg::open_on(&node, url)))
    };
    match item {
        markdown::Item::Heading(level, text) => {
            let size = match level {
                markdown::HeadingLevel::H1 => T_PAGE,
                markdown::HeadingLevel::H2 => T_HEAD,
                _ => T_TITLE,
            };
            rich(text, size).font(theme::SANS_SEMI).into()
        }
        markdown::Item::Paragraph(text) => rich(text, T_BODY).into(),
        markdown::Item::CodeBlock {
            language, lines, ..
        } => {
            let diff = language.as_deref() == Some("diff");
            let rows = lines.iter().map(|line| {
                // a span carries its own font, so the block's style sets the monospace one
                let mono = markdown::Style {
                    font: MONO,
                    ..style
                };
                let r = rich_text(line.spans(mono))
                    .size(T_META)
                    .color(FG)
                    .wrapping(Wrapping::None);
                // a diff block colors whole lines by their sign, as the tool diffs do
                let first = line
                    .spans(style)
                    .first()
                    .and_then(|s| s.text.chars().next());
                match first {
                    Some('+') if diff => r.color(POS),
                    Some('-') if diff => r.color(NEG),
                    Some('@') if diff => r.color(FG_3),
                    _ => r,
                }
                .into()
            });
            container(
                scrollable(Column::with_children(rows).padding(SP2))
                    .direction(scrollable::Direction::Horizontal(Default::default())),
            )
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_S))
            .into()
        }
        markdown::Item::List { start, bullets } => {
            Column::with_children(bullets.iter().enumerate().map(|(n, b)| {
                let (items, mark) = match b {
                    markdown::Bullet::Point { items } => (
                        items,
                        match start {
                            Some(s) => format!("{}.", s + n as u64),
                            None => "•".into(),
                        },
                    ),
                    markdown::Bullet::Task { items, done } => {
                        (items, if *done { "[x]" } else { "[ ]" }.into())
                    }
                };
                row![t(mark, T_BODY, FG_3), blocks(node, items)]
                    .spacing(SP2)
                    .into()
            }))
            .spacing(SP1)
            .into()
        }
        markdown::Item::Quote(items) => row![iced::widget::rule::vertical(2), blocks(node, items)]
            .spacing(SP3)
            .height(Length::Shrink)
            .into(),
        markdown::Item::Rule => container(space())
            .height(1)
            .width(Length::Fill)
            .style(|_| surface(LINE, LINE, 0.0))
            .into(),
        markdown::Item::Image { alt, .. } => rich(alt, T_BODY).color(FG_3).into(),
        // `md_items` turns tables into code blocks; this is only reached for one it missed
        markdown::Item::Table { columns, .. } => {
            Row::with_children(columns.iter().map(|c| blocks(node, &c.header)))
                .spacing(SP3)
                .into()
        }
    }
}

/// Markdown items of `text`. A table becomes a code block of aligned columns first: iced 0.14
/// parses its rows but keeps them private (`markdown::Row::cells`), so it could not be drawn.
/// shortcut: cell text keeps its Markdown marks; draw real cells once iced exposes rows
fn md_items(text: &str) -> Vec<markdown::Item> {
    markdown::parse(&tables_as_code(text)).collect()
}

/// GFM tables (a `|` header line, then a `|---|` separator) as fenced blocks, columns padded.
fn tables_as_code(text: &str) -> String {
    let cells = |l: &str| -> Vec<String> {
        let l = l.trim().trim_start_matches('|').trim_end_matches('|');
        l.split('|').map(|c| c.trim().to_string()).collect()
    };
    let sep = |l: &str| {
        let l = l.trim();
        l.starts_with('|') && l.contains('-') && l.chars().all(|c| "|-: ".contains(c))
    };
    let lines: Vec<&str> = text.lines().collect();
    let (mut out, mut i, mut fence) = (String::new(), 0, false);
    while i < lines.len() {
        let l = lines[i];
        fence ^= l.trim_start().starts_with("```");
        let table =
            !fence && l.trim_start().starts_with('|') && lines.get(i + 1).is_some_and(|n| sep(n));
        if !table {
            out += l;
            out.push('\n');
            i += 1;
            continue;
        }
        let mut rows = vec![cells(l)];
        i += 2;
        while i < lines.len() && lines[i].trim_start().starts_with('|') {
            rows.push(cells(lines[i]));
            i += 1;
        }
        let n = rows.iter().map(Vec::len).max().unwrap_or(0);
        let width = |c: usize| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(|s| s.chars().count())
                .max()
                .unwrap_or(0)
        };
        let widths: Vec<usize> = (0..n).map(width).collect();
        let line = |r: &[String]| {
            let padded = (0..n).map(|c| {
                let s = r.get(c).map_or("", String::as_str);
                format!("{s}{}", " ".repeat(widths[c] - s.chars().count()))
            });
            padded.collect::<Vec<_>>().join("  ").trim_end().to_string()
        };
        out += "```\n";
        out += &line(&rows[0]);
        out.push('\n');
        out += &widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("  ");
        out.push('\n');
        for r in &rows[1..] {
            out += &line(r);
            out.push('\n');
        }
        out += "```\n";
    }
    out
}

/// Text that wraps at word boundaries (the house `t` keeps one line).
fn prose<'a>(s: &str, size: f32, color: iced::Color) -> iced::widget::Text<'a> {
    t(s.to_string(), size, color).wrapping(Wrapping::Word)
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

/// A question: what the tool would do and the answers. "Always" sends the CLI's own
/// suggestions unchanged and says what they save.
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
    let head = state_word_at(
        SessionState::Waiting,
        &if tool_name == "AskUserQuestion" {
            "Claude asks".to_string()
        } else {
            format!("Allow {tool_name}? {}", summary(input))
        },
        T_BODY,
    )
    .wrapping(Wrapping::Word);
    // sent, no word from the daemon yet: no second click
    let state_line = state_line.or(pane.answered.contains(request_id).then_some("sending"));
    let key = &pane.session;
    if let Some(word) = state_line {
        // settled: one quiet line, the card is for questions still open
        return t(
            format!("{word}: {tool_name} {}", summary(input)),
            T_META,
            FG_3,
        )
        .font(MONO)
        .into();
    }
    let mut col = iced::widget::column![head].spacing(SP2);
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
    // the user's own version of the proposed text replaces the one field it came from
    let field = editable(tool_name);
    let editing = pane.editing.get(request_id);
    let mut input = input.clone();
    if let (Some(f), Some(c)) = (field, editing) {
        input[f] = Value::String(c.text());
    }
    // AskUserQuestion: its options are buttons, and the answers go back in `updatedInput`
    // (question text -> label, several comma-separated), Answer once each has one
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
                .push(t(question.to_string(), T_BODY, FG).wrapping(Wrapping::Word))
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
    let mut buttons = row![].spacing(SP2).align_y(Alignment::Center);
    if ready {
        let label = if tool_name == "AskUserQuestion" {
            "Answer"
        } else {
            "Allow"
        };
        buttons = buttons.push(btn(label, Kind::Primary, true, None, answer(allow.clone())));
    }
    let saved = saves(suggestions);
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
    if let Some(f) = field {
        let edit = match editing {
            Some(_) => btn("Discard edit", Kind::Normal, true, None, edit_msg(None)),
            None => {
                let text = input[f].as_str().unwrap_or_default().to_string();
                btn("Edit", Kind::Normal, true, None, edit_msg(Some(text)))
            }
        };
        buttons = buttons.push(edit);
    }
    // with text in the message line, Deny sends it as what to do instead
    let deny = if pane.draft.trim().is_empty() {
        answer(Answer::deny(""))
    } else {
        Msg::Term(TermMsg::FeedDenyWith(key.clone(), request_id.to_string()))
    };
    let label = if pane.draft.trim().is_empty() {
        "Deny"
    } else {
        "Deny, tell Claude"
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
                background: theme::CANVAS.into(),
                border: components::edge(
                    if matches!(s, iced::widget::text_editor::Status::Focused { .. }) {
                        theme::DECOR
                    } else {
                        theme::LINE_2
                    },
                    R_S,
                ),
                placeholder: FG_3,
                value: FG,
                selection: theme::LINE_2,
            });
        col = col.push(editor);
    }
    col = col.push(buttons);
    if !saved.is_empty() {
        col = col.push(t(format!("Always saves: {saved}"), T_META, FG_3));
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

/// The input field a file tool's text comes in, which the user may edit before Allow (as
/// the VS Code extension does, with its table); MultiEdit has several and is not offered.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A table's rows survive as an aligned code block; a `|` line inside a fence stays.
    #[test]
    fn a_table_keeps_its_rows() {
        let md = "Sizes:\n\n| file | lines |\n|---|--:|\n| a.rs | 12 |\n| long.rs | 3 |\n\n```\n| not | a table |\n|---|---|\n```\n";
        assert_eq!(
            tables_as_code(md),
            "Sizes:\n\n```\nfile     lines\n-------  -----\na.rs     12\nlong.rs  3\n```\n\n```\n| not | a table |\n|---|---|\n```\n"
        );
        assert!(md_items(md)
            .iter()
            .all(|i| !matches!(i, markdown::Item::Table { .. })));
    }

    /// A queued message counts as taken only by an echo after it was sent.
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

    /// The picker's models from an `initialize` reply (its shape as claude sends it).
    #[test]
    fn models_come_from_initialize() {
        let init = json!({"models": [{"value": "sonnet", "resolvedModel": "claude-sonnet-5-5",
            "displayName": "Sonnet 5.5", "description": "x"}]});
        let m = models(&init);
        assert_eq!(
            (
                m[0].value.as_str(),
                m[0].resolved.as_str(),
                m[0].label.as_str()
            ),
            ("sonnet", "claude-sonnet-5-5", "Sonnet 5.5")
        );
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
