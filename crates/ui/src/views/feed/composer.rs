//! VS Code-style multiline composer for the headless feed (Variant C: Claude Accent):
//! - Live `/slash-command` and `@file` highlighting inside `text_editor`
//! - Floating autocomplete popover for `/` commands (from `initialize` + `system/init` + built-ins)
//!   and `@` project files, with keyboard navigation (`↑`/`↓`/`Tab`/`Enter`/`Esc`)
//! - Attached clipboard image chips, prompt history (`↑`/`↓`), `Shift+Tab` mode cycling
//! - Integrated bottom toolbar: permission mode, model, `/` & `@` triggers, context meter,
//!   and Stop (`■`) / warm terracotta Send (`↑`) controls.

use super::diff::split_path;
use super::fs;
use super::highlight::{composer_format, ComposerHighlighter};
use crate::views::El;
use crate::workspace::{ModelOpt, SlashCmd, TermScreen};
use crate::{Msg, TermMsg};
use iced::keyboard::{self, key};
use iced::widget::text_editor::{self, Binding, KeyPress};
use iced::widget::{
    button, container, mouse_area, pick_list, row, space, text_editor as editor_widget, Column, Row,
};
use iced::{Alignment, Background, Border, Color, Length, Padding, Shadow, Vector};
use protoagent_ui_lib::components::{
    btn, edge, icon, icon_btn_s, t, Kind, ICON_ARROW_UP, ICON_AT, ICON_CLOSE, ICON_FILE,
    ICON_FILE_CODE, ICON_IMAGE, ICON_SHIELD, ICON_SLASH, ICON_SPARK, ICON_STOP,
};
use protoagent_ui_lib::theme::{
    BTN_BG, CANVAS, DECOR, FG, FG_2, FG_3, HOVER, H_CTL, LINE_2, MONO, MONO_SEMI, NEG, OVERLAY,
    PICKED, POS, RAISED, R_L, R_M, R_PILL, R_S, SANS, SANS_SEMI, SCRIM, SP1, SP2, SP3, SP_S, SP_XS,
    SYN_FN, SYN_KW, T_BODY, T_CAP, T_META,
};

/// Base permission modes the picker offers; `auto` is added when the model catalog supports it.
const BASE_MODES: [&str; 3] = ["default", "acceptEdits", "plan"];

/// Built-in slash commands always available as fallback before `initialize` responds.
const BUILTIN_COMMANDS: &[(&str, &str, &str)] = &[
    (
        "compact",
        "Compact conversation context to free tokens",
        "[focus]",
    ),
    ("clear", "Clear conversation history and start fresh", ""),
    ("plan", "Switch to plan mode for read-only analysis", ""),
    (
        "review",
        "Review current changes or a pull request",
        "[target]",
    ),
    (
        "model",
        "Switch the active model for this session",
        "[name]",
    ),
    ("cost", "Show token usage and session cost breakdown", ""),
    ("context", "Inspect current context window usage", ""),
    ("help", "Show available slash commands and shortcuts", ""),
];

/// Max completion candidates shown in the floating popover.
const MAX_POPUP_ITEMS: usize = 7;

/// Next permission mode in the `Shift+Tab` cycle.
pub(crate) fn next_mode(current: &str, supports_auto: bool) -> &'static str {
    let modes: &[&str] = if supports_auto {
        &["default", "acceptEdits", "plan", "auto"]
    } else {
        &BASE_MODES
    };
    let idx = modes.iter().position(|m| *m == current).unwrap_or(0);
    modes[(idx + 1) % modes.len()]
}

/// An active `/command` or `@file` completion token at the composer cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Query {
    Slash {
        line: usize,
        start: usize,
        end: usize,
        prefix: String,
    },
    File {
        line: usize,
        start: usize,
        end: usize,
        prefix: String,
    },
}

impl Query {
    pub(crate) fn raw_key(&self) -> String {
        match self {
            Self::Slash { prefix, .. } => format!("/{prefix}"),
            Self::File { prefix, .. } => format!("@{prefix}"),
        }
    }
}

/// Detect whether the cursor sits at the end of a `/prefix` or `@prefix` token.
pub(crate) fn active_query(content: &text_editor::Content) -> Option<Query> {
    let cursor = content.cursor();
    let line_idx = cursor.position.line;
    let col = cursor.position.column;
    let line = content.line(line_idx)?;
    let line_str = line.text;
    let end = col.min(line_str.len());
    if !line_str.is_char_boundary(end) {
        return None;
    }
    let before = &line_str[..end];
    let token_start = before.rfind(char::is_whitespace).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &before[token_start..];
    if let Some(rest) = token.strip_prefix('/') {
        if !rest.contains('/') {
            return Some(Query::Slash {
                line: line_idx,
                start: token_start,
                end,
                prefix: rest.to_string(),
            });
        }
    } else if let Some(rest) = token.strip_prefix('@') {
        return Some(Query::File {
            line: line_idx,
            start: token_start,
            end,
            prefix: rest.to_string(),
        });
    }
    None
}

/// A rendered item inside the completion popover.
#[derive(Debug, Clone)]
enum Candidate {
    Command(SlashCmd),
    File(String),
}

impl Candidate {
    fn replacement(&self) -> String {
        match self {
            Self::Command(c) => format!("/{} ", c.name),
            Self::File(path) => format!("@{path} "),
        }
    }
}

/// Build the merged, filtered list of completion candidates for `pane`.
fn candidates(pane: &TermScreen, feed_cmds: &[String], query: &Query) -> Vec<Candidate> {
    match query {
        Query::Slash { prefix, .. } => {
            let needle = prefix.to_ascii_lowercase();
            let mut merged: Vec<SlashCmd> = pane.commands.clone();
            for name in feed_cmds {
                if !merged.iter().any(|c| c.name == *name) {
                    let desc = BUILTIN_COMMANDS
                        .iter()
                        .find(|(n, ..)| *n == name.as_str())
                        .map_or("", |(_, d, _)| *d);
                    let hint = BUILTIN_COMMANDS
                        .iter()
                        .find(|(n, ..)| *n == name.as_str())
                        .map_or("", |(_, _, h)| *h);
                    merged.push(SlashCmd {
                        name: name.clone(),
                        description: desc.to_string(),
                        argument_hint: hint.to_string(),
                    });
                }
            }
            for (name, desc, hint) in BUILTIN_COMMANDS {
                if !merged.iter().any(|c| c.name == *name) {
                    merged.push(SlashCmd {
                        name: (*name).to_string(),
                        description: (*desc).to_string(),
                        argument_hint: (*hint).to_string(),
                    });
                }
            }
            let mut filtered: Vec<SlashCmd> = merged
                .into_iter()
                .filter(|c| {
                    needle.is_empty()
                        || c.name.to_ascii_lowercase().contains(&needle)
                        || c.description.to_ascii_lowercase().contains(&needle)
                })
                .collect();
            filtered.sort_by_key(|c| {
                let low = c.name.to_ascii_lowercase();
                (!low.starts_with(&needle), low)
            });
            filtered
                .into_iter()
                .take(MAX_POPUP_ITEMS)
                .map(Candidate::Command)
                .collect()
        }
        Query::File { prefix, .. } => {
            let needle = prefix.to_ascii_lowercase();
            let mut matched: Vec<String> = pane
                .files
                .iter()
                .filter(|f| needle.is_empty() || f.to_ascii_lowercase().contains(&needle))
                .cloned()
                .collect();
            matched.sort_by_key(|f| {
                let (_, name) = split_path(f);
                let name_low = name.to_ascii_lowercase();
                (
                    !name_low.starts_with(&needle),
                    !name_low.contains(&needle),
                    f.len(),
                )
            });
            matched
                .into_iter()
                .take(MAX_POPUP_ITEMS)
                .map(Candidate::File)
                .collect()
        }
    }
}

/// Number of currently visible completion items for keyboard wrapping (`FeedCompleteMove`).
pub(crate) fn candidate_count(pane: &TermScreen) -> usize {
    let Some(q) = active_query(&pane.draft_editor) else {
        return 0;
    };
    if pane.complete_dismissed.as_deref() == Some(q.raw_key().as_str()) {
        return 0;
    }
    let feed_cmds = pane
        .shared
        .lock()
        .unwrap()
        .feed
        .lock()
        .unwrap()
        .feed()
        .slash_commands
        .clone();
    candidates(pane, &feed_cmds, &q).len()
}

/// Replace the active `/prefix` or `@prefix` token in `pane.draft_editor` with `replacement`.
pub(crate) fn apply_completion(pane: &mut TermScreen, replacement: &str) {
    let Some(q) = active_query(&pane.draft_editor) else {
        return;
    };
    let (target_line, start, end) = match q {
        Query::Slash {
            line, start, end, ..
        }
        | Query::File {
            line, start, end, ..
        } => (line, start, end),
    };
    let mut lines: Vec<String> = pane
        .draft_editor
        .lines()
        .map(|l| l.text.to_string())
        .collect();
    if let Some(l) = lines.get_mut(target_line) {
        if start <= end && end <= l.len() {
            l.replace_range(start..end, replacement);
        }
    }
    let joined = lines.join("\n");
    pane.set_draft(&joined);
    pane.complete_idx = 0;
    pane.complete_dismissed = None;
}

/// Assignment-derived model catalog and CLI defaults for agents that do not report them
/// over `control_request` (e.g. `agy`). Derived directly from `App` at view time so there
/// is no imperative init race with `Conn::Connected` or `NavMsg::ProjectLoaded`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ComposerDefaults {
    pub models: Vec<ModelOpt>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub effort_requires_model: bool,
    pub sub_model_options: Vec<ModelOpt>,
    pub sub_models: std::collections::HashMap<crate::workspace::SubModelRole, String>,
}

/// Deterministic `text_editor` widget ID for a headless feed composer, unique per session
/// across all split panes and OS windows.
pub(crate) fn feed_composer_id(session: &crate::SessionKey) -> iced::widget::Id {
    iced::widget::Id::from(format!("feed-composer:{}:{}", session.node, session.id))
}

/// Returns `true` when `kp` matches an app shortcut in `Ctx::Terminal` or the global
/// project-search chord (`Ctrl/Cmd+Shift+F`), so `text_editor` yields it to `App::handle_key`.
pub(crate) fn is_app_hotkey(keymap: &crate::keys_table::Keymap, kp: &KeyPress) -> bool {
    let m = kp.modifiers;
    let latin = crate::keys_table::latin_key(&kp.key, kp.physical_key);
    if crate::app::is_project_search_chord(&kp.key, latin.as_ref(), m) {
        return true;
    }
    let ctx = crate::keys_table::Ctx::Terminal;
    keymap
        .hit(&kp.key, &kp.modified_key, m, ctx)
        .or_else(|| {
            let l = latin.as_ref()?;
            keymap.hit(l, l, m, ctx)
        })
        .is_some()
}

/// Render the floating completion / MCP popup + VS Code-style multiline composer dock.
#[allow(clippy::too_many_arguments)]
pub(crate) fn composer<'a>(
    pane: &'a TermScreen,
    (model, mode, used, window): (String, String, u64, u64),
    feed_cmds: &[String],
    mcp_servers: &[protoagent_core::feed::McpServer],
    suggestion: Option<&str>,
    busy: bool,
    agent_kind: protoagent_core::agent::AgentKind,
    controls: bool,
    defaults: &ComposerDefaults,
    keymap: &'a crate::keys_table::Keymap,
    input_blocked: bool,
) -> El<'a> {
    let key = &pane.session;
    let query = active_query(&pane.draft_editor)
        .filter(|q| pane.complete_dismissed.as_deref() != Some(q.raw_key().as_str()));
    let items: Vec<Candidate> = query
        .as_ref()
        .map(|q| candidates(pane, feed_cmds, q))
        .unwrap_or_default();
    let popup_open = !items.is_empty();
    let selected_idx = if popup_open {
        pane.complete_idx.min(items.len() - 1)
    } else {
        0
    };
    let selected_replacement = popup_open.then(|| items[selected_idx].replacement());
    let draft_empty = pane.draft.is_empty();
    let ghost_suggestion = (draft_empty && !popup_open)
        .then(|| suggestion.map(String::from))
        .flatten();
    let placeholder_text = match &ghost_suggestion {
        Some(s) => format!("{s}  — Tab"),
        None => format!(
            "Message {}…  Type / for commands, @ for files",
            super::agent_display_name(agent_kind)
        ),
    };
    let can_history =
        !pane.history.is_empty() && (pane.draft.is_empty() || pane.history_idx.is_some());

    let k_bind = key.clone();
    let accept_ghost = ghost_suggestion.clone();
    let editor =
        editor_widget(&pane.draft_editor)
            .id(feed_composer_id(key))
            .placeholder(placeholder_text)
            .font(SANS)
            .size(fs(T_BODY))
            .padding(Padding::from([SP2, SP3]))
            .height(Length::Shrink)
            .min_height(46.0)
            .max_height(180.0)
            .on_action({
                let k = key.clone();
                move |a| Msg::Term(TermMsg::FeedEditorAction(k.clone(), a))
            })
            .highlight_with::<ComposerHighlighter>((), composer_format)
            .key_binding(move |kp: KeyPress| {
                if input_blocked || !matches!(kp.status, text_editor::Status::Focused { .. }) {
                    return None;
                }
                if is_app_hotkey(keymap, &kp) {
                    return None;
                }
                let named = match kp.key.as_ref() {
                    keyboard::Key::Named(n) => Some(n),
                    _ => None,
                };
                if popup_open {
                    match named {
                        Some(key::Named::ArrowUp) => {
                            return Some(Binding::Custom(Msg::Term(TermMsg::FeedCompleteMove(
                                k_bind.clone(),
                                -1,
                            ))));
                        }
                        Some(key::Named::ArrowDown) => {
                            return Some(Binding::Custom(Msg::Term(TermMsg::FeedCompleteMove(
                                k_bind.clone(),
                                1,
                            ))));
                        }
                        Some(key::Named::Tab) => {
                            if let Some(rep) = &selected_replacement {
                                return Some(Binding::Custom(Msg::Term(
                                    TermMsg::FeedCompletePick(k_bind.clone(), rep.clone()),
                                )));
                            }
                        }
                        Some(key::Named::Enter) if !kp.modifiers.shift() => {
                            if let Some(rep) = &selected_replacement {
                                return Some(Binding::Custom(Msg::Term(
                                    TermMsg::FeedCompletePick(k_bind.clone(), rep.clone()),
                                )));
                            }
                        }
                        Some(key::Named::Escape) => {
                            return Some(Binding::Custom(Msg::Term(TermMsg::FeedCompleteDismiss(
                                k_bind.clone(),
                            ))));
                        }
                        _ => {}
                    }
                } else {
                    if named == Some(key::Named::Tab) && kp.modifiers.is_empty() {
                        if let Some(sug) = &accept_ghost {
                            return Some(Binding::Custom(Msg::Term(TermMsg::FeedDraft(
                                k_bind.clone(),
                                sug.clone(),
                            ))));
                        }
                    }
                    if can_history && kp.modifiers.is_empty() {
                        match named {
                            Some(key::Named::ArrowUp) => {
                                return Some(Binding::Custom(Msg::Term(TermMsg::FeedHistory(
                                    k_bind.clone(),
                                    -1,
                                ))));
                            }
                            Some(key::Named::ArrowDown) => {
                                return Some(Binding::Custom(Msg::Term(TermMsg::FeedHistory(
                                    k_bind.clone(),
                                    1,
                                ))));
                            }
                            _ => {}
                        }
                    }
                }
                if named == Some(key::Named::Enter) && !kp.modifiers.shift() {
                    return Some(Binding::Custom(Msg::Term(TermMsg::FeedSend(
                        k_bind.clone(),
                    ))));
                }
                if kp.modifiers.command()
                    && !kp.modifiers.alt()
                    && matches!(kp.physical_key, key::Physical::Code(key::Code::KeyV))
                {
                    return Some(Binding::Custom(Msg::Term(TermMsg::Paste)));
                }
                match Binding::from_key_press(kp) {
                    Some(Binding::Paste) => Some(Binding::Custom(Msg::Term(TermMsg::Paste))),
                    other => other,
                }
            })
            .style(|_, _| text_editor::Style {
                background: Color::TRANSPARENT.into(),
                border: Border::default(),
                placeholder: FG_3,
                value: FG,
                selection: PICKED,
            });

    let catalog: &[ModelOpt] = if !pane.models.is_empty() {
        &pane.models
    } else {
        &defaults.models
    };
    let current_model = pane
        .model
        .clone()
        .or_else(|| defaults.model.clone())
        .unwrap_or(model);
    let current_effort = pane.effort.clone().or_else(|| defaults.effort.clone());
    let selected_model = (catalog.iter())
        .find(|m| m.resolved == current_model || m.value == current_model)
        .cloned()
        .or_else(|| {
            (!current_model.is_empty()).then(|| ModelOpt {
                value: current_model.clone(),
                resolved: current_model.clone(),
                label: short_model(&current_model),
                effort_levels: Vec::new(),
                sub_roles: &[],
            })
        });
    let mut effort_opts: Vec<String> = selected_model
        .as_ref()
        .or_else(|| {
            (!defaults.effort_requires_model)
                .then(|| catalog.first())
                .flatten()
        })
        .map(|m| m.effort_levels.clone())
        .unwrap_or_default();
    if !effort_opts.is_empty() {
        if let Some(cur_e) = current_effort.as_ref() {
            if !cur_e.is_empty() && !effort_opts.iter().any(|e| e == cur_e) {
                effort_opts.push(cur_e.clone());
            }
        }
    }
    let effort_picker: Option<El<'a>> = (!effort_opts.is_empty()).then(|| {
        let key = key.clone();
        row![
            icon(ICON_SPARK, 11.0, FG_3),
            pick_list(effort_opts, current_effort, move |lvl: String| {
                Msg::Term(TermMsg::FeedSetEffort(key.clone(), lvl))
            })
            .placeholder("effort")
            .width(Length::Shrink)
            .text_size(fs(T_CAP))
            .padding([3.0, SP2])
            .style(|_, s| subtle_picker_style(s)),
        ]
        .spacing(SP_XS)
        .align_y(Alignment::Center)
        .into()
    });
    let set_model = {
        let key = key.clone();
        move |m: ModelOpt| Msg::Term(TermMsg::FeedSetModel(key.clone(), m.value))
    };
    let model_opts = if catalog.is_empty() {
        selected_model.iter().cloned().collect()
    } else {
        catalog.to_vec()
    };
    let has_models = !model_opts.is_empty();
    let sub_roles = selected_model.as_ref().map(|m| m.sub_roles).unwrap_or(&[]);
    let mut model_picker = pick_list(model_opts, selected_model, set_model)
        .placeholder("model")
        .width(Length::Shrink)
        .text_size(fs(T_CAP))
        .padding([3.0, SP2])
        .style(|_, s| subtle_picker_style(s));
    if controls {
        model_picker = model_picker.on_open(Msg::Term(TermMsg::FeedModels(key.clone())));
    }

    let sub_pickers: Vec<El<'a>> =
        if !sub_roles.is_empty() && !defaults.sub_model_options.is_empty() {
            sub_roles
                .iter()
                .map(|&role| {
                    let selected = pane
                        .sub_models
                        .get(&role)
                        .or_else(|| defaults.sub_models.get(&role))
                        .filter(|s| !s.is_empty())
                        .map(|raw| {
                            defaults
                                .sub_model_options
                                .iter()
                                .find(|o| o.value == *raw || o.label == *raw)
                                .cloned()
                                .unwrap_or_else(|| ModelOpt {
                                    value: raw.clone(),
                                    resolved: raw.clone(),
                                    label: raw.clone(),
                                    effort_levels: Vec::new(),
                                    sub_roles: &[],
                                })
                        });
                    let key = key.clone();
                    row![
                        t(role.label(), fs(T_CAP), FG_3),
                        pick_list(
                            defaults.sub_model_options.clone(),
                            selected,
                            move |m: ModelOpt| {
                                Msg::Term(TermMsg::FeedSetSubModel(key.clone(), role, m.value))
                            },
                        )
                        .placeholder("default")
                        .width(Length::Shrink)
                        .text_size(fs(T_CAP))
                        .padding([3.0, SP2])
                        .style(|_, s| subtle_picker_style(s)),
                    ]
                    .spacing(SP_XS)
                    .align_y(Alignment::Center)
                    .into()
                })
                .collect()
        } else {
            Vec::new()
        };

    let cur_mode = pane.mode.clone().unwrap_or(mode);
    let set_mode = {
        let key = key.clone();
        move |m: String| {
            let r = protoagent_protocol::SessionControl::SetPermissionMode { mode: m };
            Msg::Term(TermMsg::FeedControl(key.clone(), r))
        }
    };
    let mut mode_opts: Vec<String> = BASE_MODES.map(String::from).to_vec();
    if pane.supports_auto_mode || cur_mode == "auto" {
        mode_opts.push("auto".to_string());
    }
    if !cur_mode.is_empty() && !mode_opts.iter().any(|m| m == &cur_mode) {
        mode_opts.push(cur_mode.clone());
    }
    let mode_picker = row![
        icon(ICON_SHIELD, 12.0, FG_3),
        pick_list(
            mode_opts,
            Some(cur_mode.clone()).filter(|m| !m.is_empty()),
            set_mode,
        )
        .placeholder("mode")
        .width(Length::Shrink)
        .text_size(fs(T_CAP))
        .padding([3.0, SP2])
        .style(|_, s| subtle_picker_style(s)),
    ]
    .spacing(SP_XS)
    .align_y(Alignment::Center);

    let slash_btn = icon_btn_s(
        ICON_SLASH,
        Kind::Quiet,
        Msg::Term(TermMsg::FeedInsertPrefix(key.clone(), '/')),
    );
    let at_btn = icon_btn_s(
        ICON_AT,
        Kind::Quiet,
        Msg::Term(TermMsg::FeedInsertPrefix(key.clone(), '@')),
    );

    let context_el: Option<El<'a>> = (window > 0).then(|| {
        let pct = ((used * 100) / window).min(100);
        let fill_w = (36.0 * (pct as f32 / 100.0)).max(if used > 0 { 3.0 } else { 0.0 });
        let bar = container(
            container(space::horizontal())
                .width(fill_w)
                .height(4)
                .style(|_| container::Style {
                    background: Some(Background::Color(FG_2)),
                    border: Border {
                        radius: R_PILL.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
        )
        .width(36)
        .height(4)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE_2)),
            border: Border {
                radius: R_PILL.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        row![
            bar,
            t(
                format!("{pct}% · {}/{}", super::tokens(used), super::tokens(window)),
                fs(T_CAP),
                FG_3,
            )
        ]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center)
        .into()
    });

    let has_payload = !pane.draft.trim().is_empty() || !pane.attachments.is_empty();
    let send_btn = send_button(key.clone(), has_payload, super::agent_accent(agent_kind));
    let stop_btn = busy.then(|| stop_button(key.clone(), pane.stopping));

    let mcp_btn: Option<El<'a>> = (!mcp_servers.is_empty()).then(|| {
        let connected = mcp_servers
            .iter()
            .filter(|m| m.status.eq_ignore_ascii_case("connected"))
            .count();
        let label = format!("MCP {connected}/{}", mcp_servers.len());
        let kind = if pane.mcp_open {
            Kind::Normal
        } else {
            Kind::Quiet
        };
        btn(
            &label,
            kind,
            true,
            None,
            Msg::Term(TermMsg::FeedMcpToggle(key.clone())),
        )
        .into()
    });

    let cur_mode_label = pane.mode.clone().unwrap_or_else(|| cur_mode.clone());
    let mut toolbar = row![].spacing(SP1 + SP_XS).align_y(Alignment::Center);
    if controls {
        toolbar = toolbar.push(mode_picker).push(model_picker);
        if let Some(eff) = effort_picker {
            toolbar = toolbar.push(eff);
        }
        for sp in sub_pickers {
            toolbar = toolbar.push(sp);
        }
    } else {
        if !cur_mode_label.is_empty() {
            toolbar = toolbar.push(
                row![
                    icon(ICON_SHIELD, 12.0, FG_3),
                    t(cur_mode_label, fs(T_CAP), FG_3)
                ]
                .spacing(SP_XS)
                .align_y(Alignment::Center),
            );
        }
        if has_models {
            toolbar = toolbar.push(model_picker);
            if let Some(eff) = effort_picker {
                toolbar = toolbar.push(eff);
            }
            for sp in sub_pickers {
                toolbar = toolbar.push(sp);
            }
        } else if !current_model.is_empty() {
            toolbar = toolbar.push(t(short_model(&current_model), fs(T_CAP), FG_3));
        }
    }
    toolbar = toolbar.push(slash_btn).push(at_btn);
    if let Some(m) = mcp_btn {
        toolbar = toolbar.push(m);
    }
    toolbar = toolbar.push(space::horizontal());
    if let Some(ctx) = context_el {
        toolbar = toolbar.push(ctx);
    }
    if let Some(stop) = stop_btn {
        toolbar = toolbar.push(stop);
    }
    toolbar = toolbar.push(send_btn);

    let toolbar = container(toolbar)
        .padding(Padding {
            top: SP1,
            right: SP2,
            bottom: SP2,
            left: SP2,
        })
        .width(Length::Fill);

    let total_chips = pane.attachments.len() + pane.uploading.len();
    let attachments_slot: El<'a> = if total_chips > 0 {
        let mut chips = Row::new().spacing(SP1 + SP_XS).align_y(Alignment::Center);
        for (idx, att) in pane.attachments.iter().enumerate() {
            let ic = if att.is_image { ICON_IMAGE } else { ICON_FILE };
            let chip = container(
                row![
                    icon(ic, 12.0, SYN_FN),
                    t(
                        format!(
                            "{} · {}",
                            att.label,
                            protoagent_core::feed::format_byte_size(att.size_bytes)
                        ),
                        fs(T_CAP),
                        FG_2
                    )
                    .font(MONO),
                    icon_btn_s(
                        ICON_CLOSE,
                        Kind::Quiet,
                        Msg::Term(TermMsg::FeedRemoveAttachment(key.clone(), idx)),
                    ),
                ]
                .spacing(SP1)
                .align_y(Alignment::Center),
            )
            .padding([SP_XS, SP2])
            .style(|_| container::Style {
                background: Some(Background::Color(OVERLAY)),
                border: edge(LINE_2, R_S),
                ..Default::default()
            });
            chips = chips.push(chip);
        }
        for pending in &pane.uploading {
            let ic = if pending.is_image {
                ICON_IMAGE
            } else {
                ICON_FILE
            };
            let chip = container(
                row![
                    icon(ic, 12.0, FG_3),
                    t(format!("Uploading {}…", pending.label), fs(T_CAP), FG_3).font(MONO),
                ]
                .spacing(SP1)
                .align_y(Alignment::Center),
            )
            .padding([SP_XS, SP2])
            .style(|_| container::Style {
                background: Some(Background::Color(OVERLAY)),
                border: edge(LINE_2, R_S),
                ..Default::default()
            });
            chips = chips.push(chip);
        }
        let body: El<'a> = if total_chips > 1 {
            chips.wrap().vertical_spacing(SP1).into()
        } else {
            chips.into()
        };
        container(body)
            .padding(Padding {
                top: SP2,
                right: SP3,
                bottom: 0.0,
                left: SP3,
            })
            .into()
    } else {
        container(space::horizontal().width(0).height(0))
            .width(Length::Fill)
            .height(Length::Shrink)
            .into()
    };
    let card_col = Column::new()
        .width(Length::Fill)
        .push(attachments_slot)
        .push(editor)
        .push(toolbar);

    let card = container(card_col)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(RAISED)),
            border: edge(DECOR, R_L),
            shadow: Shadow {
                color: SCRIM,
                offset: Vector::new(0.0, 4.0),
                blur_radius: 14.0,
            },
            ..Default::default()
        });

    let popup_slot: El<'a> = if popup_open {
        container(completion_popup(key, &items, selected_idx, query.as_ref()))
            .padding(Padding {
                bottom: SP1,
                ..Default::default()
            })
            .width(Length::Fill)
            .into()
    } else if pane.mcp_open && !mcp_servers.is_empty() {
        container(mcp_popup(mcp_servers))
            .padding(Padding {
                bottom: SP1,
                ..Default::default()
            })
            .width(Length::Fill)
            .into()
    } else {
        container(space::horizontal().width(0).height(0))
            .width(Length::Fill)
            .height(Length::Shrink)
            .into()
    };
    let stack_col = Column::new()
        .spacing(0)
        .width(Length::Fill)
        .push(popup_slot)
        .push(card);

    container(container(stack_col).max_width(super::read_width()))
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: SP1,
            right: SP3,
            bottom: SP3,
            left: SP3,
        })
        .into()
}

/// Floating MCP servers status card shown above the composer when toggled.
fn mcp_popup<'a>(servers: &[protoagent_core::feed::McpServer]) -> El<'a> {
    let mut rows: Vec<El<'a>> = Vec::with_capacity(servers.len() + 1);
    rows.push(
        container(
            row![
                t("MCP servers", fs(T_CAP), FG_3).font(SANS_SEMI),
                space::horizontal(),
                t(format!("{} configured", servers.len()), fs(T_CAP), FG_3),
            ]
            .align_y(Alignment::Center),
        )
        .padding([SP1, SP2 + SP_XS])
        .into(),
    );
    for s in servers {
        let dot_color = match s.status.to_ascii_lowercase().as_str() {
            "connected" | "ok" | "ready" => POS,
            "failed" | "error" | "disconnected" => NEG,
            _ => FG_3,
        };
        let dot = container(space::horizontal())
            .width(6)
            .height(6)
            .style(move |_| container::Style {
                background: Some(Background::Color(dot_color)),
                border: Border {
                    radius: R_PILL.into(),
                    ..Default::default()
                },
                ..Default::default()
            });
        rows.push(
            container(
                row![
                    dot,
                    t(s.name.clone(), fs(T_META), FG).font(MONO_SEMI),
                    space::horizontal(),
                    t(s.status.clone(), fs(T_CAP), dot_color).font(MONO),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .padding([SP1, SP2 + SP_XS])
            .width(Length::Fill)
            .into(),
        );
    }
    container(Column::with_children(rows).spacing(1).width(Length::Fill))
        .padding(SP1)
        .width(Length::Fill)
        .clip(true)
        .style(|_| container::Style {
            background: Some(Background::Color(OVERLAY)),
            border: edge(LINE_2, R_M),
            shadow: Shadow {
                color: SCRIM,
                offset: Vector::new(0.0, 4.0),
                blur_radius: 12.0,
            },
            ..Default::default()
        })
        .into()
}

/// Floating autocomplete menu for `/` slash commands and `@` file mentions.
fn completion_popup<'a>(
    key: &crate::SessionKey,
    items: &[Candidate],
    selected: usize,
    query: Option<&Query>,
) -> El<'a> {
    let title = match query {
        Some(Query::Slash { .. }) => "Commands",
        Some(Query::File { .. }) => "Files",
        None => "",
    };
    let mut rows: Vec<El<'a>> = Vec::with_capacity(items.len() + 1);
    rows.push(
        container(
            row![
                t(title.to_string(), fs(T_CAP), FG_3).font(SANS_SEMI),
                space::horizontal(),
                t("Tab to complete", fs(T_CAP), FG_3),
            ]
            .align_y(Alignment::Center),
        )
        .padding([SP1, SP2 + SP_XS])
        .into(),
    );

    for (idx, item) in items.iter().enumerate() {
        let is_sel = idx == selected;
        let rep = item.replacement();
        let row_body: El<'a> = match item {
            Candidate::Command(cmd) => {
                let mut r = row![t(format!("/{}", cmd.name), fs(T_META), SYN_KW).font(MONO_SEMI)]
                    .spacing(SP2)
                    .align_y(Alignment::Center)
                    .width(Length::Fill);
                if !cmd.argument_hint.is_empty() {
                    r = r.push(t(cmd.argument_hint.clone(), fs(T_CAP), FG_3).font(MONO));
                }
                if !cmd.description.is_empty() {
                    let desc = crate::views::short(cmd.description.trim(), 68);
                    r = r.push(
                        container(
                            t(desc, fs(T_CAP), if is_sel { FG_2 } else { FG_3 })
                                .wrapping(iced::widget::text::Wrapping::None),
                        )
                        .width(Length::Fill)
                        .align_x(Alignment::End)
                        .clip(true),
                    );
                }
                r.into()
            }
            Candidate::File(path) => {
                let (dir, name) = split_path(path);
                let mut r = row![
                    icon(ICON_FILE_CODE, 13.0, SYN_FN),
                    t(name.to_string(), fs(T_META), FG).font(MONO_SEMI),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .width(Length::Fill);
                if !dir.is_empty() {
                    r = r.push(
                        container(
                            t(dir.to_string(), fs(T_CAP), FG_3)
                                .font(MONO)
                                .wrapping(iced::widget::text::Wrapping::None),
                        )
                        .width(Length::Fill)
                        .clip(true),
                    );
                }
                r.into()
            }
        };

        let item_el = mouse_area(
            container(row_body)
                .padding([SP_S, SP2 + SP_XS])
                .width(Length::Fill)
                .clip(true)
                .style(move |_| container::Style {
                    background: Some(Background::Color(if is_sel {
                        PICKED
                    } else {
                        Color::TRANSPARENT
                    })),
                    border: Border {
                        radius: R_S.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
        )
        .on_press(Msg::Term(TermMsg::FeedCompletePick(key.clone(), rep)))
        .interaction(iced::mouse::Interaction::Pointer);

        rows.push(item_el.into());
    }

    container(Column::with_children(rows).spacing(1.0).padding(SP1))
        .width(Length::Fill)
        .clip(true)
        .style(|_| container::Style {
            background: Some(Background::Color(OVERLAY)),
            border: edge(LINE_2, R_M),
            shadow: Shadow {
                color: SCRIM,
                offset: Vector::new(0.0, -2.0),
                blur_radius: 12.0,
            },
            ..Default::default()
        })
        .into()
}

fn send_button<'a>(key: crate::SessionKey, active: bool, accent: Color) -> El<'a> {
    let (bg, fg) = if active {
        (accent, CANVAS)
    } else {
        (BTN_BG, FG_3)
    };
    button(container(icon(ICON_ARROW_UP, 14.0, fg)).center(H_CTL))
        .padding(0)
        .style(move |_, status| {
            let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(Background::Color(if hot && !active { HOVER } else { bg })),
                border: edge(if active { bg } else { LINE_2 }, R_PILL),
                ..Default::default()
            }
        })
        .on_press(Msg::Term(TermMsg::FeedSend(key)))
        .into()
}

fn stop_button<'a>(key: crate::SessionKey, stopping: bool) -> El<'a> {
    let fg = if stopping { FG_3 } else { FG };
    button(container(icon(ICON_STOP, 12.0, fg)).center(H_CTL))
        .padding(0)
        .style(move |_, status| {
            let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(Background::Color(if hot { OVERLAY } else { BTN_BG })),
                border: edge(if hot { DECOR } else { LINE_2 }, R_PILL),
                ..Default::default()
            }
        })
        .on_press(Msg::Term(TermMsg::FeedStop(key)))
        .into()
}

fn subtle_picker_style(s: pick_list::Status) -> pick_list::Style {
    let hot = matches!(
        s,
        pick_list::Status::Hovered | pick_list::Status::Opened { .. }
    );
    pick_list::Style {
        text_color: if hot { FG } else { FG_2 },
        placeholder_color: FG_3,
        handle_color: FG_3,
        background: if hot { HOVER } else { Color::TRANSPARENT }.into(),
        border: edge(if hot { LINE_2 } else { Color::TRANSPARENT }, R_S),
    }
}

fn short_model(raw: &str) -> String {
    raw.strip_prefix("claude-").unwrap_or(raw).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_slash_and_file_queries_at_cursor() {
        let mut c = text_editor::Content::with_text("/com");
        c.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        assert_eq!(
            active_query(&c),
            Some(Query::Slash {
                line: 0,
                start: 0,
                end: 4,
                prefix: "com".into(),
            })
        );

        let mut c2 = text_editor::Content::with_text("check @src/main");
        c2.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        assert_eq!(
            active_query(&c2),
            Some(Query::File {
                line: 0,
                start: 6,
                end: 15,
                prefix: "src/main".into(),
            })
        );
    }

    #[test]
    fn cycles_permission_modes_with_and_without_auto() {
        assert_eq!(next_mode("default", false), "acceptEdits");
        assert_eq!(next_mode("plan", false), "default");
        assert_eq!(next_mode("plan", true), "auto");
        assert_eq!(next_mode("auto", true), "default");
    }

    #[test]
    fn feed_composer_ids_are_distinct_per_session() {
        let s1 = crate::SessionKey::local("s1");
        let s2 = crate::SessionKey::local("s2");
        let s3 = crate::SessionKey {
            node: crate::NodeId::new("remote"),
            id: "s1".to_string(),
        };
        assert_eq!(feed_composer_id(&s1), feed_composer_id(&s1));
        assert_ne!(feed_composer_id(&s1), feed_composer_id(&s2));
        assert_ne!(feed_composer_id(&s1), feed_composer_id(&s3));
    }

    fn is_editor_focused(
        el: &mut El<'_>,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        id: &iced::widget::Id,
    ) -> bool {
        use iced::advanced::widget::operation::{black_box, focusable, Operation, Outcome};
        let limits =
            iced::advanced::layout::Limits::new(iced::Size::ZERO, iced::Size::new(800.0, 600.0));
        let node = el.as_widget_mut().layout(tree, renderer, &limits);
        let layout = iced::advanced::Layout::new(&node);
        let mut op = focusable::is_focused(id.clone());
        {
            let mut boxed = black_box(&mut op);
            el.as_widget_mut()
                .operate(tree, layout, renderer, &mut boxed);
        }
        let outcome = op.finish();
        matches!(outcome, Outcome::Some(true))
    }

    fn focus_editor(
        el: &mut El<'_>,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        id: &iced::widget::Id,
    ) {
        use iced::advanced::widget::operation::focusable;
        let limits =
            iced::advanced::layout::Limits::new(iced::Size::ZERO, iced::Size::new(800.0, 600.0));
        let node = el.as_widget_mut().layout(tree, renderer, &limits);
        let layout = iced::advanced::Layout::new(&node);
        let mut op = focusable::focus(id.clone());
        el.as_widget_mut().operate(tree, layout, renderer, &mut op);
    }

    #[test]
    fn composer_preserves_editor_focus_across_popup_and_attachment_transitions() {
        let renderer = iced::futures::executor::block_on(
            <iced::Renderer as iced::advanced::renderer::Headless>::new(
                iced::Font::DEFAULT,
                iced::Pixels(14.0),
                Some("tiny-skia"),
            ),
        )
        .expect("headless renderer");

        let session = crate::SessionKey::local("feed-focus-test");
        let id = feed_composer_id(&session);
        let mut pane = TermScreen::new(crate::ProjectKey::local("/p"), session);
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::linux();
        let facts = ("claude-sonnet".to_string(), "default".to_string(), 0, 0);

        // 1. Initial render (popup closed, no attachments), focus the editor.
        let mut tree = {
            let mut el = composer(
                &pane,
                facts.clone(),
                &[],
                &[],
                None,
                false,
                protoagent_core::agent::AgentKind::Claude,
                true,
                &defaults,
                &keymap,
                false,
            );
            let mut tree = iced::advanced::widget::Tree::new(&el);
            focus_editor(&mut el, &mut tree, &renderer, &id);
            assert!(
                is_editor_focused(&mut el, &mut tree, &renderer, &id),
                "editor should be focused initially"
            );
            tree
        };

        // 2. Typing `/` opens the completion popup: focus must remain in the editor.
        pane.set_draft("/");
        {
            let mut el_popup = composer(
                &pane,
                facts.clone(),
                &[],
                &[],
                None,
                false,
                protoagent_core::agent::AgentKind::Claude,
                true,
                &defaults,
                &keymap,
                false,
            );
            tree.diff(&el_popup);
            assert!(
                is_editor_focused(&mut el_popup, &mut tree, &renderer, &id),
                "editor must stay focused when completion popup opens"
            );
        }

        // 3. Picking a command closes the popup: focus must remain in the editor.
        apply_completion(&mut pane, "/compact ");
        {
            let mut el_picked = composer(
                &pane,
                facts.clone(),
                &[],
                &[],
                None,
                false,
                protoagent_core::agent::AgentKind::Claude,
                true,
                &defaults,
                &keymap,
                false,
            );
            tree.diff(&el_picked);
            assert!(
                is_editor_focused(&mut el_picked, &mut tree, &renderer, &id),
                "editor must stay focused when completion popup closes"
            );
        }

        // 4. Adding an attachment chip: focus must remain in the editor.
        pane.attachments.push(crate::workspace::AttachedFile {
            label: "img.png".to_string(),
            payload: crate::workspace::AttachmentPayload::Inline {
                media_type: "image/png".to_string(),
                base64: String::new(),
            },
            size_bytes: 1024,
            is_image: true,
        });
        {
            let mut el_att = composer(
                &pane,
                facts.clone(),
                &[],
                &[],
                None,
                false,
                protoagent_core::agent::AgentKind::Claude,
                true,
                &defaults,
                &keymap,
                false,
            );
            tree.diff(&el_att);
            assert!(
                is_editor_focused(&mut el_att, &mut tree, &renderer, &id),
                "editor must stay focused when attachment chip is added"
            );
        }

        // 5. Removing the attachment chip: focus must remain in the editor.
        pane.attachments.clear();
        {
            let mut el_no_att = composer(
                &pane,
                facts,
                &[],
                &[],
                None,
                false,
                protoagent_core::agent::AgentKind::Claude,
                true,
                &defaults,
                &keymap,
                false,
            );
            tree.diff(&el_no_att);
            assert!(
                is_editor_focused(&mut el_no_att, &mut tree, &renderer, &id),
                "editor must stay focused when attachment chip is removed"
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send_composer_key(
        el: &mut El<'_>,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        key: keyboard::Key,
        modified_key: keyboard::Key,
        physical_key: key::Physical,
        modifiers: keyboard::Modifiers,
        text: Option<&str>,
    ) -> (bool, Vec<Msg>) {
        let limits =
            iced::advanced::layout::Limits::new(iced::Size::ZERO, iced::Size::new(800.0, 600.0));
        let node = el.as_widget_mut().layout(tree, renderer, &limits);
        let layout = iced::advanced::Layout::new(&node);
        let mut msgs = Vec::new();
        let mut shell = iced::advanced::Shell::new(&mut msgs);
        let mut clipboard = iced::advanced::clipboard::Null;
        let event = iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            modified_key,
            physical_key,
            location: keyboard::Location::Standard,
            modifiers,
            text: text.map(Into::into),
            repeat: false,
        });
        el.as_widget_mut().update(
            tree,
            &event,
            layout,
            iced::mouse::Cursor::Unavailable,
            renderer,
            &mut clipboard,
            &mut shell,
            &iced::Rectangle::with_size(iced::Size::new(800.0, 600.0)),
        );
        (shell.is_event_captured(), msgs)
    }

    #[test]
    fn focused_composer_yields_app_hotkeys_to_app() {
        let renderer = iced::futures::executor::block_on(
            <iced::Renderer as iced::advanced::renderer::Headless>::new(
                iced::Font::DEFAULT,
                iced::Pixels(14.0),
                Some("tiny-skia"),
            ),
        )
        .expect("headless renderer");

        let session = crate::SessionKey::local("feed-hotkey-test");
        let id = feed_composer_id(&session);
        let pane = TermScreen::new(crate::ProjectKey::local("/p"), session);
        let defaults = ComposerDefaults::default();
        let facts = ("claude-sonnet".to_string(), "default".to_string(), 0, 0);

        let linux = crate::keys_table::Keymap::linux();
        let mut el = composer(
            &pane,
            facts.clone(),
            &[],
            &[],
            None,
            false,
            protoagent_core::agent::AgentKind::Claude,
            true,
            &defaults,
            &linux,
            false,
        );
        let mut tree = iced::advanced::widget::Tree::new(&el);
        focus_editor(&mut el, &mut tree, &renderer, &id);

        let ch = |s: &str| keyboard::Key::Character(s.into());
        let code = |c: key::Code| key::Physical::Code(c);
        let m = keyboard::Modifiers::CTRL;
        let ms = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;

        let linux_cases = [
            (
                "Ctrl+B",
                ch("b"),
                ch("b"),
                code(key::Code::KeyB),
                m,
                Some("b"),
            ),
            (
                "Ctrl+1",
                ch("1"),
                ch("1"),
                code(key::Code::Digit1),
                m,
                Some("1"),
            ),
            (
                "Ctrl+,",
                ch(","),
                ch(","),
                code(key::Code::Comma),
                m,
                Some(","),
            ),
            (
                "Ctrl+Shift+D",
                ch("d"),
                ch("D"),
                code(key::Code::KeyD),
                ms,
                Some("D"),
            ),
            (
                "Ctrl+Shift+F",
                ch("f"),
                ch("F"),
                code(key::Code::KeyF),
                ms,
                Some("F"),
            ),
            (
                "Alt+ArrowLeft",
                keyboard::Key::Named(key::Named::ArrowLeft),
                keyboard::Key::Named(key::Named::ArrowLeft),
                code(key::Code::ArrowLeft),
                keyboard::Modifiers::ALT,
                None,
            ),
            (
                "Alt+Shift+ArrowDown",
                keyboard::Key::Named(key::Named::ArrowDown),
                keyboard::Key::Named(key::Named::ArrowDown),
                code(key::Code::ArrowDown),
                keyboard::Modifiers::ALT | keyboard::Modifiers::SHIFT,
                None,
            ),
            (
                "Ctrl+PageDown",
                keyboard::Key::Named(key::Named::PageDown),
                keyboard::Key::Named(key::Named::PageDown),
                code(key::Code::PageDown),
                m,
                None,
            ),
            (
                "Ctrl+Shift+C",
                ch("c"),
                ch("C"),
                code(key::Code::KeyC),
                ms,
                Some("C"),
            ),
            // Russian layout: physical Latin key maps via `latin_key`
            (
                "Ctrl+и (Ru B)",
                ch("и"),
                ch("и"),
                code(key::Code::KeyB),
                m,
                Some("и"),
            ),
            (
                "Ctrl+Shift+В (Ru D)",
                ch("в"),
                ch("В"),
                code(key::Code::KeyD),
                ms,
                Some("В"),
            ),
            (
                "Ctrl+б (Ru ,)",
                ch("б"),
                ch("б"),
                code(key::Code::Comma),
                m,
                Some("б"),
            ),
        ];

        for (label, key, mod_key, phys, mods, text) in linux_cases {
            let (captured, msgs) = send_composer_key(
                &mut el, &mut tree, &renderer, key, mod_key, phys, mods, text,
            );
            assert!(!captured, "{label} should not be captured by composer");
            assert!(msgs.is_empty(), "{label} should not publish composer msgs");
        }

        // Focused composer still handles normal Russian typing, Enter, and Linux Ctrl+C
        let (captured_ru, _) = send_composer_key(
            &mut el,
            &mut tree,
            &renderer,
            ch("п"),
            ch("п"),
            code(key::Code::KeyG),
            keyboard::Modifiers::empty(),
            Some("п"),
        );
        assert!(captured_ru, "plain Russian character should be captured");

        #[cfg(not(target_os = "macos"))]
        {
            let (captured_ctrl_c, _) = send_composer_key(
                &mut el,
                &mut tree,
                &renderer,
                ch("c"),
                ch("c"),
                code(key::Code::KeyC),
                m,
                None,
            );
            assert!(
                captured_ctrl_c,
                "plain Ctrl+C on Linux should be captured by editor"
            );
        }

        let (captured_enter, enter_msgs) = send_composer_key(
            &mut el,
            &mut tree,
            &renderer,
            keyboard::Key::Named(key::Named::Enter),
            keyboard::Key::Named(key::Named::Enter),
            code(key::Code::Enter),
            keyboard::Modifiers::empty(),
            None,
        );
        assert!(captured_enter, "focused Enter should be captured");
        assert!(
            enter_msgs
                .iter()
                .any(|m| matches!(m, Msg::Term(TermMsg::FeedSend(_)))),
            "focused Enter should publish FeedSend"
        );

        // macOS keymap: Cmd+T, Cmd+B, Cmd+1
        let macos = crate::keys_table::Keymap::macos();
        let mut el_mac = composer(
            &pane,
            facts,
            &[],
            &[],
            None,
            false,
            protoagent_core::agent::AgentKind::Claude,
            true,
            &defaults,
            &macos,
            false,
        );
        let mut tree_mac = iced::advanced::widget::Tree::new(&el_mac);
        focus_editor(&mut el_mac, &mut tree_mac, &renderer, &id);
        let cmd = keyboard::Modifiers::LOGO;
        for (label, key, phys, text) in [
            ("Cmd+T", ch("t"), code(key::Code::KeyT), Some("t")),
            ("Cmd+B", ch("b"), code(key::Code::KeyB), Some("b")),
            ("Cmd+1", ch("1"), code(key::Code::Digit1), Some("1")),
        ] {
            let (captured, msgs) = send_composer_key(
                &mut el_mac,
                &mut tree_mac,
                &renderer,
                key.clone(),
                key,
                phys,
                cmd,
                text,
            );
            assert!(!captured, "{label} should not be captured by composer");
            assert!(msgs.is_empty(), "{label} should not publish composer msgs");
        }
    }

    #[test]
    fn unfocused_composer_ignores_enter_and_paste() {
        let renderer = iced::futures::executor::block_on(
            <iced::Renderer as iced::advanced::renderer::Headless>::new(
                iced::Font::DEFAULT,
                iced::Pixels(14.0),
                Some("tiny-skia"),
            ),
        )
        .expect("headless renderer");

        let session = crate::SessionKey::local("feed-unfocused-test");
        let pane = TermScreen::new(crate::ProjectKey::local("/p"), session);
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::linux();
        let facts = ("claude-sonnet".to_string(), "default".to_string(), 0, 0);

        let mut el = composer(
            &pane,
            facts,
            &[],
            &[],
            None,
            false,
            protoagent_core::agent::AgentKind::Claude,
            true,
            &defaults,
            &keymap,
            false,
        );
        let mut tree = iced::advanced::widget::Tree::new(&el);

        let (captured_enter, msgs_enter) = send_composer_key(
            &mut el,
            &mut tree,
            &renderer,
            keyboard::Key::Named(key::Named::Enter),
            keyboard::Key::Named(key::Named::Enter),
            key::Physical::Code(key::Code::Enter),
            keyboard::Modifiers::empty(),
            None,
        );
        assert!(!captured_enter, "unfocused Enter must not be captured");
        assert!(msgs_enter.is_empty(), "unfocused Enter must not send");

        let (captured_paste, msgs_paste) = send_composer_key(
            &mut el,
            &mut tree,
            &renderer,
            keyboard::Key::Character("v".into()),
            keyboard::Key::Character("v".into()),
            key::Physical::Code(key::Code::KeyV),
            keyboard::Modifiers::CTRL,
            None,
        );
        assert!(!captured_paste, "unfocused Ctrl+V must not be captured");
        assert!(msgs_paste.is_empty(), "unfocused Ctrl+V must not paste");
    }

    #[test]
    fn focused_composer_yields_all_keys_when_overlay_open() {
        let renderer = iced::futures::executor::block_on(
            <iced::Renderer as iced::advanced::renderer::Headless>::new(
                iced::Font::DEFAULT,
                iced::Pixels(14.0),
                Some("tiny-skia"),
            ),
        )
        .expect("headless renderer");

        let session = crate::SessionKey::local("feed-overlay-test");
        let id = feed_composer_id(&session);
        let pane = TermScreen::new(crate::ProjectKey::local("/p"), session);
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::linux();
        let facts = ("claude-sonnet".to_string(), "default".to_string(), 0, 0);

        let mut el = composer(
            &pane,
            facts,
            &[],
            &[],
            None,
            false,
            protoagent_core::agent::AgentKind::Claude,
            true,
            &defaults,
            &keymap,
            true,
        );
        let mut tree = iced::advanced::widget::Tree::new(&el);
        focus_editor(&mut el, &mut tree, &renderer, &id);

        let ch = |s: &str| keyboard::Key::Character(s.into());
        let code = |c: key::Code| key::Physical::Code(c);
        for (label, key, phys, mods, text) in [
            (
                "Alt+ArrowDown",
                keyboard::Key::Named(key::Named::ArrowDown),
                code(key::Code::ArrowDown),
                keyboard::Modifiers::ALT,
                None,
            ),
            (
                "1",
                ch("1"),
                code(key::Code::Digit1),
                keyboard::Modifiers::empty(),
                Some("1"),
            ),
            (
                "Enter",
                keyboard::Key::Named(key::Named::Enter),
                code(key::Code::Enter),
                keyboard::Modifiers::empty(),
                None,
            ),
            (
                "a",
                ch("a"),
                code(key::Code::KeyA),
                keyboard::Modifiers::empty(),
                Some("a"),
            ),
        ] {
            let (captured, msgs) = send_composer_key(
                &mut el,
                &mut tree,
                &renderer,
                key.clone(),
                key,
                phys,
                mods,
                text,
            );
            assert!(
                !captured,
                "{label} must not be captured when an overlay blocks feed input"
            );
            assert!(
                msgs.is_empty(),
                "{label} must not publish composer msgs when an overlay blocks feed input"
            );
        }
    }
}
