//! One feed item to its element: user and assistant messages, thinking, notices and turn ends.

use super::*;
use iced::widget::{column, row};
use iced::Color;

pub(super) fn item<'c, 'e>(rcx: CardRenderCtx<'c, 'e>, idx: usize, item: &Item) -> El<'e> {
    let ctx = rcx.state;
    match item {
        Item::User {
            text,
            uuid,
            attachments,
        } => user(ctx, text, uuid, attachments, agent_accent(rcx.agent_kind)),
        Item::Text { text, .. } => {
            if let Some(parsed) = rcx.cache.md.get(&idx) {
                assistant_text(ctx, idx, parsed, text)
            } else {
                let parsed = CachedMd::parse_with(text, highlight::code_block_spans);
                assistant_text(ctx, idx, &parsed, text)
            }
        }
        Item::Thinking { text, .. } => thinking(ctx, idx, text),
        Item::Tool {
            id,
            name,
            kind,
            input,
            result,
            is_error,
            patch,
            substeps,
            output_blob,
            ..
        } => {
            let expanded = output_blob
                .as_ref()
                .and_then(|b| ctx.expanded_blob(&b.sha256));
            let card = tool(
                rcx,
                idx,
                ToolCall {
                    id,
                    name,
                    kind: *kind,
                    input,
                    result: expanded.map(|e| e.text.as_str()).or(result.as_deref()),
                    is_error: *is_error,
                    patch,
                    substeps,
                },
            );
            if let Some(blob) = output_blob.as_ref() {
                match expanded {
                    None => column![
                        card,
                        row![btn(
                            &format!(
                                "Load full output ({})",
                                protoagent_core::feed::format_byte_size(blob.bytes)
                            ),
                            Kind::Quiet,
                            true,
                            None,
                            Msg::Term(TermMsg::FeedBlobGet {
                                session: ctx.session().clone(),
                                sha256: blob.sha256.clone(),
                                offset: 0,
                                limit: 1_048_576,
                            }),
                        )]
                    ]
                    .spacing(SP1)
                    .into(),
                    Some(e) if !e.eof => column![
                        card,
                        row![btn(
                            &format!(
                                "Load more output ({} / {})",
                                protoagent_core::feed::format_byte_size(e.next_offset),
                                protoagent_core::feed::format_byte_size(
                                    e.total_bytes.max(blob.bytes)
                                )
                            ),
                            Kind::Quiet,
                            true,
                            None,
                            Msg::Term(TermMsg::FeedBlobGet {
                                session: ctx.session().clone(),
                                sha256: blob.sha256.clone(),
                                offset: e.next_offset,
                                limit: 1_048_576,
                            }),
                        )]
                    ]
                    .spacing(SP1)
                    .into(),
                    Some(_) => card,
                }
            } else {
                card
            }
        }
        Item::Permission {
            request_id,
            tool_name,
            kind,
            input,
            suggestions,
            state,
            options,
            ..
        } => {
            if !options.is_empty() {
                acp_cards::acp_permission_card(
                    ctx.session().clone(),
                    request_id,
                    tool_name,
                    &summary(input),
                    options,
                    *state,
                )
            } else {
                permission(
                    rcx,
                    request_id,
                    tool_name,
                    *kind,
                    input,
                    suggestions,
                    *state,
                )
            }
        }
        Item::Plan { entries } => acp_cards::plan_card(entries),
        Item::Elicitation {
            request_id,
            message,
            schema,
            resolved,
        } => {
            if *resolved {
                notice_line(&format!("Answered: {message}"))
            } else {
                acp_cards::elicitation_card(
                    ctx.session().clone(),
                    request_id,
                    message,
                    schema,
                    |k| ctx.elicitation_draft(k),
                )
            }
        }
        Item::AuthRequired {
            message,
            auth_methods,
            terminal_cmd,
            ..
        } => acp_cards::auth_required_card(
            ctx.session().clone(),
            message,
            auth_methods,
            terminal_cmd.as_deref(),
        ),
        Item::TurnEnd {
            cost_usd,
            error,
            error_kind,
        } => {
            if matches!(
                error_kind,
                Some(protoagent_protocol::events::TurnErrorKind::LoopAborted)
            ) {
                acp_cards::loop_warning_card(
                    ctx.session().clone(),
                    error.as_deref().unwrap_or("Loop guard aborted turn"),
                )
            } else {
                turn_end(*cost_usd, error.as_deref())
            }
        }
        Item::Notice { text } => {
            if text.starts_with("Context compacted") || text.starts_with("Compacted") {
                acp_cards::compaction_divider(text)
            } else if text.starts_with("Loop guard") {
                acp_cards::loop_warning_card(ctx.session().clone(), text)
            } else {
                notice_line(text)
            }
        }
        Item::Ext {
            namespace,
            kind,
            payload,
            scope_id,
        } => ext::render_ext_card(
            ctx.session().clone(),
            namespace,
            kind,
            payload,
            scope_id.as_deref(),
        ),
        Item::Unknown(raw) => t(raw.chars().take(200).collect::<String>(), fs(T_CAP), FG_3)
            .font(MONO)
            .wrapping(Wrapping::WordOrGlyph)
            .width(Length::Fill)
            .into(),
    }
}

/// Detect CLI-synthesized interruption messages so they render as quiet notices, not user cards.
pub(super) fn is_interruption_notice(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("[Request interrupted by user") && t.ends_with(']')
}

pub(super) fn notice_line<'a>(text: &str) -> El<'a> {
    let rule = || {
        container(space::horizontal())
            .height(1)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(LINE)),
                ..Default::default()
            })
    };
    row![rule(), t(text.to_string(), fs(T_CAP), FG_3), rule()]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
}

/// Quiet Conductor-style turn footer: cost metadata + chips of files edited in this turn.
pub(super) fn turn_footer<'a>(cost_usd: f64, files: &[(String, usize, usize)]) -> El<'a> {
    let mut r = iced::widget::Row::new()
        .spacing(SP2)
        .align_y(Alignment::Center);
    if cost_usd > 0.0 {
        r = r.push(t(format!("${cost_usd:.4}"), fs(T_CAP), FG_3).font(MONO));
    }
    for (name, added, removed) in files {
        let mut chip_row = row![
            icon(ICON_FILE, 11.0, FG_3),
            t(name.clone(), fs(T_CAP), FG_2).font(MONO),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center);
        if *added > 0 {
            chip_row = chip_row.push(t(format!("+{added}"), fs(T_CAP), theme::POS).font(MONO));
        }
        if *removed > 0 {
            chip_row = chip_row.push(t(format!("−{removed}"), fs(T_CAP), theme::NEG).font(MONO));
        }
        let chip = container(chip_row)
            .padding([SP_XS, SP2])
            .style(|_| surface(RAISED, LINE, R_S));
        r = r.push(chip);
    }
    if cost_usd <= 0.0 && files.is_empty() {
        return space::horizontal().height(1).into();
    }
    container(r.wrap().vertical_spacing(SP1))
        .width(Length::Fill)
        .into()
}

pub(super) fn turn_end<'a>(cost_usd: f64, error: Option<&str>) -> El<'a> {
    match error {
        Some(e) => {
            let s = if cost_usd > 0.0 {
                format!("turn failed: {e} · ${cost_usd:.4}")
            } else {
                format!("turn failed: {e}")
            };
            container(state_word_at(SessionState::Error, &s, fs(T_CAP)).wrapping(Wrapping::Word))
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
                row![
                    rule,
                    t(format!("${cost_usd:.4}"), fs(T_CAP), FG_3).font(MONO)
                ]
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
pub(super) fn thinking<'c, 'e>(ctx: CardStateRef<'c>, idx: usize, text: &str) -> El<'e> {
    let fold_id = format!("think-{idx}");
    let open = ctx.is_toggled(&fold_id);
    let lines_n = text.lines().count().max(1);
    let head = mouse_area(
        row![
            chevron(open),
            icon(ICON_SPARK, 12.0, FG_3),
            t("Thought", fs(T_CAP), FG_3).font(SANS_SEMI),
            t(
                if lines_n == 1 {
                    "1 line".to_string()
                } else {
                    format!("{lines_n} lines")
                },
                fs(T_CAP),
                FG_3,
            ),
        ]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center),
    )
    .on_press(Msg::Term(TermMsg::FeedFold(ctx.session().clone(), fold_id)))
    .interaction(iced::mouse::Interaction::Pointer);

    if !open {
        return head.into();
    }
    let body = container(prose(text, fs(T_META), FG_3))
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

/// A right-aligned user bubble with the agent's accent dot, attached file/image chips,
/// Fork & Undo actions, and highlighted `/commands` and `@files`.
pub(super) fn user<'c, 'e>(
    ctx: CardStateRef<'c>,
    text: &str,
    uuid: &str,
    attachments: &[protoagent_core::feed::UserAttachment],
    accent: Color,
) -> El<'e> {
    if is_interruption_notice(text) {
        let clean = text.trim().trim_start_matches('[').trim_end_matches(']');
        return notice_line(clean);
    }

    let key = ctx.session();
    let chips_el: Option<El<'e>> = (!attachments.is_empty()).then(|| {
        let mut chips = iced::widget::Row::new()
            .spacing(SP1 + SP_XS)
            .align_y(Alignment::Center);
        for att in attachments {
            let ic = if att.is_image { ICON_IMAGE } else { ICON_FILE };
            let chip = container(
                row![
                    icon(ic, 12.0, accent),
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
                ]
                .spacing(SP1)
                .align_y(Alignment::Center),
            )
            .padding([SP_XS, SP2])
            .style(|_| container::Style {
                background: Some(Background::Color(RAISED)),
                border: edge(LINE_2, R_S),
                ..Default::default()
            });
            chips = chips.push(chip);
        }
        chips.wrap().vertical_spacing(SP1).into()
    });

    let has_text = !text.trim().is_empty();
    let asked = ctx.rewind().filter(|(u, _)| u == uuid);
    let show_actions = !uuid.is_empty() && asked.is_none();
    let (header_chips, body) = match (has_text, chips_el) {
        (false, Some(chips)) => (
            None,
            row![container(chips).width(Length::Shrink)]
                .spacing(SP2)
                .align_y(Alignment::Start),
        ),
        (_, chips) => {
            let msg_text = selectable::selectable_rich(user_message_spans(text))
                .selection(current_selection())
                .size(fs(T_BODY))
                .wrapping(Wrapping::Word)
                .width(Length::Shrink);
            (chips, row![msg_text].spacing(SP2).align_y(Alignment::Start))
        }
    };

    let mut col = column![].spacing(SP2);
    if let Some(chips) = header_chips {
        col = col.push(chips);
    }
    col = col.push(body);
    if let Some((_, dry)) = asked {
        let cancel = btn(
            "Cancel",
            Kind::Normal,
            true,
            None,
            Msg::Term(TermMsg::FeedRewindCancel(key.clone())),
        );
        let line = match dry {
            None => row![t("checking what would change…", fs(T_META), FG_3), cancel],
            Some(v) => {
                let files: Vec<&str> = (v["filesChanged"].as_array().into_iter().flatten())
                    .filter_map(Value::as_str)
                    .collect();
                if files.is_empty() || v["canRewind"] == false {
                    row![
                        t("no file changes to undo since here", fs(T_META), FG_3),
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
                        prose(&what, fs(T_META), FG_2).width(Length::Fill),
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
        .max_width(560.0)
        .style(|_| container::Style {
            background: Some(Background::Color(OVERLAY)),
            border: Border {
                radius: R_L.into(),
                ..Default::default()
            },
            ..Default::default()
        });
    let top_row = row![space::horizontal(), bubble]
        .width(Length::Fill)
        .align_y(Alignment::Center);
    if show_actions {
        let fork = Msg::Session(crate::SessionMsg::ForkAt {
            session: key.clone(),
            at: uuid.to_string(),
        });
        let undo = Msg::Term(TermMsg::FeedRewind(key.clone(), uuid.to_string(), true));
        let action_txt = |label: &'static str, msg| {
            mouse_area(t(label, fs(T_CAP), FG_3))
                .on_press(msg)
                .interaction(iced::mouse::Interaction::Pointer)
        };
        let meta_row = row![
            space::horizontal(),
            action_txt("Fork", fork),
            t("·", fs(T_CAP), FG_3),
            action_txt("Undo", undo),
        ]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        return column![
            top_row,
            container(meta_row).padding(Padding::ZERO.right(SP2))
        ]
        .spacing(SP_XS)
        .width(Length::Fill)
        .into();
    }
    top_row.into()
}

/// Text that wraps at word boundaries.
pub(super) fn prose<'a>(s: &str, size: f32, color: Color) -> iced::widget::Text<'a> {
    t(s.to_string(), size, color)
        .line_height(1.45)
        .wrapping(Wrapping::Word)
}
