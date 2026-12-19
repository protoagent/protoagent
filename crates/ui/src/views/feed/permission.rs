//! A permission question card: Allow / Always / Deny, AskUserQuestion options, editable
//! proposals and the rules an answer saves.

use super::*;
use iced::widget::{column, row};

/// A permission question: what the tool would do (Plan Mode Markdown card for `ExitPlanMode`,
/// inline diff for file edits, highlighted command for Bash), and the action buttons.
#[allow(clippy::too_many_arguments)]
pub(super) fn permission<'a>(
    pane: &'a TermScreen,
    request_id: &str,
    tool_name: &str,
    kind: ToolKind,
    input: &Value,
    suggestions: &Value,
    state: PermissionState,
    cache: &FeedRenderCache,
    agent_kind: AgentKind,
    keymap: &'a crate::keys_table::Keymap,
    input_blocked: bool,
) -> El<'a> {
    let kind = kind.resolve(tool_name);
    let agent_name = agent_display_name(agent_kind);
    let state_line = match state {
        PermissionState::Pending => None,
        PermissionState::Resolved => Some("answered"),
        PermissionState::Cancelled => Some("cancelled"),
    };
    let is_plan = kind == ToolKind::Plan;
    let head = state_word_at(
        SessionState::Waiting,
        &if kind == ToolKind::Ask {
            format!("{agent_name} asks")
        } else if is_plan {
            "Plan ready for review".to_string()
        } else {
            format!("Allow {tool_name}?")
        },
        fs(T_BODY),
    )
    .wrapping(Wrapping::Word);
    let state_line = state_line.or(pane.answered.contains(request_id).then_some("sending"));
    let key = &pane.session;
    if let Some(word) = state_line {
        return t(
            format!("{word}: {tool_name} {}", summary(input)),
            fs(T_CAP),
            FG_3,
        )
        .font(MONO)
        .into();
    }

    let target = summary(input);
    let mut head_row = row![head].spacing(SP2).align_y(Alignment::Center);
    if kind != ToolKind::Ask && !is_plan && !target.is_empty() {
        head_row = head_row.push(if kind == ToolKind::Shell {
            El::from(
                selectable::selectable_rich(bash_spans(&target))
                    .selection(current_selection())
                    .size(fs(T_META))
                    .wrapping(Wrapping::Word),
            )
        } else {
            t(target, fs(T_META), FG_2).font(MONO).into()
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
    let field = editable(kind, tool_name);
    let editing = pane.editing.get(request_id);
    let mut input = input.clone();
    if let (Some(f), Some(c)) = (field, editing) {
        input[f] = Value::String(c.text());
    }

    if editing.is_none() {
        if is_plan {
            if let Some(parsed) = cache.perm_md.get(request_id) {
                col = col.push(
                    container(render_cached_blocks(&pane.session.node, parsed))
                        .padding(SP3)
                        .width(Length::Fill)
                        .style(|_| surface(DEPTH, LINE, R_M)),
                );
            }
        } else if let Some(diff) = cache.perm_diffs.get(request_id).filter(|d| !d.is_empty()) {
            col = col.push(inline_diff(diff, SHOWN));
        }
    }

    let mut ready = true;
    if kind == ToolKind::Ask {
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
                .push(semi(question.to_string(), fs(T_BODY), FG).wrapping(Wrapping::Word))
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
            let label = if kind == ToolKind::Ask {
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
    let has_draft = !pane.draft.trim().is_empty();
    let deny = if !has_draft {
        answer(Answer::deny(""))
    } else {
        Msg::Term(TermMsg::FeedDenyWith(key.clone(), request_id.to_string()))
    };
    let deny_with_note = format!("Deny, tell {agent_name}");
    let label = match (is_plan, has_draft) {
        (true, false) => "Keep planning",
        (true, true) => "Revise with note",
        (false, false) => "Deny",
        (false, true) => deny_with_note.as_str(),
    };
    buttons = buttons.push(btn(label, Kind::Danger, true, None, deny));
    let stop = Answer::stop();
    buttons = buttons.push(btn("Stop", Kind::Normal, true, None, answer(stop)));
    if let Some(c) = editing {
        let (key, rid) = (key.clone(), request_id.to_string());
        let editor = iced::widget::text_editor(c)
            .on_action(move |a| Msg::Term(TermMsg::FeedEditAction(key.clone(), rid.clone(), a)))
            .font(MONO)
            .size(fs(T_META))
            .height(Length::Shrink)
            .max_height(320)
            .padding(SP2)
            .key_binding(move |kp| {
                if input_blocked
                    || !matches!(kp.status, iced::widget::text_editor::Status::Focused { .. })
                    || composer::is_app_hotkey(keymap, &kp)
                {
                    return None;
                }
                iced::widget::text_editor::Binding::from_key_press(kp)
            })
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
        col = col.push(t(format!("Always saves: {saved}"), fs(T_CAP), FG_3));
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

pub(super) fn editable(kind: ToolKind, tool: &str) -> Option<&'static str> {
    if tool == "NotebookEdit" {
        return Some("new_source");
    }
    match kind.resolve(tool) {
        ToolKind::Edit => Some("new_string"),
        ToolKind::Write => Some("content"),
        ToolKind::Plan => Some("plan"),
        ToolKind::Read
        | ToolKind::Search
        | ToolKind::Shell
        | ToolKind::Subagent
        | ToolKind::Ask
        | ToolKind::Fetch
        | ToolKind::Other => None,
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
