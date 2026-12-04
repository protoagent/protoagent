//! The feed of a headless Claude session (`core::feed`): messages, tool calls with their
//! diffs, permission questions with answer buttons, and an input line for the next message.

use super::*;
use crate::data::SessionState;
use components::{btn, state_mark, state_word_at, surface, t, wait_ring, Kind};
use iced::widget::text::Wrapping;
use iced::widget::{scrollable, text_input};
use protoagent_core::feed::{diff_lines, Item, PermissionState};
use serde_json::{json, Value};
use theme::{
    FG, FG_2, FG_3, LINE, MONO, NEG, POS, RAISED, R_L, SP1, SP2, SP3, TERM_ASK, T_BODY, T_META,
};

/// Lines of a tool's result or diff shown under its call; the rest is cut with a count.
const SHOWN: usize = 12;

/// Items drawn: the view is rebuilt every frame, so a long session shows its latest ones.
const DRAWN: usize = 200;

/// A headless Claude session's pane body.
pub(crate) fn feed_pane<'a>(pane: &'a TermScreen) -> El<'a> {
    let key = &pane.session;
    let feed = Arc::clone(&pane.shared.lock().unwrap().feed);
    let items: Vec<El> = {
        let f = feed.lock().unwrap();
        let all = &f.feed.items;
        let skip = all.len().saturating_sub(DRAWN);
        let earlier = (skip > 0).then(|| t(format!("{skip} earlier items"), T_META, FG_3).into());
        (earlier.into_iter())
            .chain(all[skip..].iter().map(|i| item(pane, i)))
            .collect()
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
    .spacing(SP2)
    .padding(SP2)
    .align_y(Alignment::Center);
    iced::widget::column![list, input].into()
}

fn item<'a>(pane: &TermScreen, item: &Item) -> El<'a> {
    match item {
        Item::User { text } => container(prose(text, T_BODY, FG))
            .padding(SP2)
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_L))
            .into(),
        Item::Text { text } => prose(text, T_BODY, FG).into(),
        Item::Thinking { text } => prose(text, T_META, FG_3).into(),
        Item::Tool {
            name,
            input,
            result,
            is_error,
            ..
        } => tool(name, input, result.as_deref(), *is_error),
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
            state_word_at(state, &s, T_META)
                .wrapping(Wrapping::Word)
                .into()
        }
        Item::Unknown(raw) => t(raw.chars().take(200).collect::<String>(), T_META, FG_3).into(),
    }
}

/// A tool call: its name and main argument, then its diff or result, cut to `SHOWN` lines.
fn tool<'a>(name: &str, input: &Value, result: Option<&str>, is_error: bool) -> El<'a> {
    let state = match (result, is_error) {
        (None, _) => SessionState::Running,
        (Some(_), true) => SessionState::Error,
        (Some(_), false) => SessionState::Done,
    };
    let head = row![
        state_mark(state),
        t(name.to_string(), T_META, FG).font(theme::MONO_SEMI),
        t(summary(input), T_META, FG_2).font(MONO),
    ]
    .spacing(SP2);
    // a refused or failed call changed nothing: its error, not its diff
    let diff = if is_error {
        Vec::new()
    } else {
        diff_lines(name, input)
    };
    let mut body: Vec<El> = diff
        .iter()
        .take(SHOWN)
        .map(|(sign, l)| {
            let c = if *sign == '+' { POS } else { NEG };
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
            (lines.iter().take(SHOWN)).map(|l| state_word_at(state, l, T_META).font(MONO).into()),
        );
        total = total.max(lines.len());
    }
    if total > SHOWN {
        body.push(t(format!("… {} more lines", total - SHOWN), T_META, FG_3).into());
    }
    iced::widget::column![head, Column::with_children(body).padding([0.0, SP3])]
        .spacing(SP1)
        .into()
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
    pane: &TermScreen,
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
        &format!("Allow {tool_name}? {}", summary(input)),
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
    let answer = |response: Value| {
        Msg::Term(TermMsg::FeedAnswer(
            key.clone(),
            request_id.to_string(),
            response,
        ))
    };
    let allow = json!({"behavior": "allow", "updatedInput": input});
    let mut buttons = row![btn(
        "Allow",
        Kind::Primary,
        true,
        None,
        answer(allow.clone())
    )]
    .spacing(SP2)
    .align_y(Alignment::Center);
    let saved = saves(suggestions);
    if !saved.is_empty() {
        let mut always = allow;
        always["updatedPermissions"] = suggestions.clone();
        buttons = buttons.push(btn("Always", Kind::Normal, true, None, answer(always)));
    }
    let deny = json!({"behavior": "deny", "message": "The user denied this tool use."});
    buttons = buttons.push(btn("Deny", Kind::Danger, true, None, answer(deny)));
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
