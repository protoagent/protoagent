//! Pure feed consumer folding canonical `protoagent_acp_v1` events into [`Feed`] items.
//!
//! Imports canonical wire DTOs from `protoagent_protocol::events` (`ARCH-01`: zero
//! `protocol -> core` dependency).

use super::{Feed, Item, PermissionState, ToolKind, UserAttachment};
use protoagent_protocol::events::{CanonicalEnvelope, CanonicalEvent};
use serde_json::Value;

/// Returns `true` when `line` is a JSON object with top-level `"proto": "acp"`.
pub fn is_acp_line(line: &str) -> bool {
    if !line.contains("\"proto\"") {
        return false;
    }
    #[derive(serde::Deserialize)]
    struct ProtoHeader<'a> {
        #[serde(default, borrow)]
        proto: Option<&'a str>,
    }
    serde_json::from_str::<ProtoHeader<'_>>(line).is_ok_and(|h| h.proto == Some("acp"))
}

/// Parses one JSONL canonical envelope line and folds it into `feed`.
pub fn apply(feed: &mut Feed, line: &str) {
    let Ok(env) = serde_json::from_str::<CanonicalEnvelope>(line) else {
        return;
    };
    apply_event(feed, env.scope_id.as_deref(), &env.event);
}

/// Zero-reparse hot-path consumer folding an in-memory [`CanonicalEvent`] into `feed`.
pub fn apply_event(feed: &mut Feed, _scope_id: Option<&str>, event: &CanonicalEvent) {
    match event {
        CanonicalEvent::Init { config_options, .. } => {
            if let Some(model) = config_options
                .iter()
                .find(|o| o.category == "model")
                .and_then(|o| o.current_value.as_deref())
            {
                feed.model = model.to_string();
            }
        }
        CanonicalEvent::AuthRequired {
            message,
            auth_methods,
            terminal_cmd,
        } => {
            feed.push_item(Item::AuthRequired {
                message: message.clone(),
                auth_methods: auth_methods.clone(),
                terminal_cmd: terminal_cmd.clone(),
            });
        }
        CanonicalEvent::User { text, attachments } => {
            let atts = attachments
                .iter()
                .map(|b| UserAttachment {
                    label: b.preview.clone(),
                    size_bytes: b.bytes,
                    is_image: b.mime.starts_with("image/"),
                })
                .collect();
            feed.push_item(Item::User {
                text: text.clone(),
                uuid: String::new(),
                attachments: atts,
            });
        }
        CanonicalEvent::TextDelta { text, .. } => {
            if let Some(Item::Text { text: existing }) = feed.items.last_mut() {
                existing.push_str(text);
            } else {
                feed.push_item(Item::Text { text: text.clone() });
            }
        }
        CanonicalEvent::ThoughtDelta { text, .. } => {
            if let Some(Item::Thinking { text: existing }) = feed.items.last_mut() {
                existing.push_str(text);
            } else {
                feed.push_item(Item::Thinking { text: text.clone() });
            }
        }
        CanonicalEvent::ToolCall {
            id,
            title,
            kind,
            input,
            ..
        } => {
            feed.push_item(Item::Tool {
                id: id.clone(),
                name: title.clone(),
                kind: map_tool_kind(kind),
                input: input.clone(),
                result: None,
                is_error: false,
                patch: Vec::new(),
                substeps: Vec::new(),
                subagent_status: None,
                subagent_task_id: None,
            });
        }
        CanonicalEvent::ToolUpdate {
            id,
            output,
            is_error,
            ..
        } => {
            if let Some(Item::Tool {
                result,
                is_error: err_flag,
                ..
            }) = feed
                .items
                .iter_mut()
                .rev()
                .find(|it| matches!(it, Item::Tool { id: tid, .. } if tid == id))
            {
                if let Some(out) = output {
                    *result = Some(out.clone());
                }
                *err_flag = *is_error;
            }
        }
        CanonicalEvent::Plan { entries } => {
            feed.push_item(Item::Plan {
                entries: entries.clone(),
            });
        }
        CanonicalEvent::PermissionRequest {
            request_id,
            tool_call_id,
            title,
            kind,
            input,
            options,
            ..
        } => {
            feed.push_item(Item::Permission {
                request_id: request_id.clone(),
                tool_use_id: tool_call_id.clone(),
                tool_name: title.clone(),
                kind: map_tool_kind(kind),
                input: input.clone(),
                suggestions: Value::Null,
                state: PermissionState::Pending,
                options: options.clone(),
            });
        }
        CanonicalEvent::PermissionResolved {
            request_id,
            outcome,
        } => {
            if let Some(Item::Permission { state, .. }) = feed.items.iter_mut().rev().find(
                |it| matches!(it, Item::Permission { request_id: rid, .. } if rid == request_id),
            ) {
                *state = if outcome == "cancelled" {
                    PermissionState::Cancelled
                } else {
                    PermissionState::Resolved
                };
            }
        }
        CanonicalEvent::ElicitationRequest {
            request_id,
            message,
            schema,
        } => {
            feed.push_item(Item::Elicitation {
                request_id: request_id.clone(),
                message: message.clone(),
                schema: schema.clone(),
            });
        }
        CanonicalEvent::Compaction {
            before_tokens,
            after_tokens,
            summary,
        } => {
            let text = match summary {
                Some(s) if !s.is_empty() => s.clone(),
                _ => match (before_tokens, after_tokens) {
                    (Some(before), Some(after)) => format!(
                        "Context compacted · {} → {}",
                        fmt_compact_tokens(*before),
                        fmt_compact_tokens(*after)
                    ),
                    _ => "context compacted".to_string(),
                },
            };
            feed.push_item(Item::Notice { text });
        }
        CanonicalEvent::Notice { message, .. } => {
            feed.push_item(Item::Notice {
                text: message.clone(),
            });
        }
        CanonicalEvent::FeedReset { .. } => {
            feed.items.clear();
        }
        CanonicalEvent::TurnReplace { .. } => {
            // Drop the trailing interrupted turn including its initiating User item so replay
            // does not duplicate the user prompt.
            while let Some(last) = feed.items.last() {
                if matches!(last, Item::TurnEnd { .. }) {
                    break;
                }
                let is_user = matches!(last, Item::User { .. });
                feed.items.pop();
                if is_user {
                    break;
                }
            }
        }
        CanonicalEvent::TurnEnd { error, usage, .. } => {
            let cost_usd = usage.as_ref().and_then(|u| u.cost_usd).unwrap_or(0.0);
            feed.push_item(Item::TurnEnd {
                cost_usd,
                error: error.clone(),
            });
        }
        CanonicalEvent::Stderr { text } => {
            feed.push_item(Item::Notice { text: text.clone() });
        }
        CanonicalEvent::SubagentScope { .. }
        | CanonicalEvent::ConfigUpdate { .. }
        | CanonicalEvent::CommandsUpdate { .. }
        | CanonicalEvent::Usage(_)
        | CanonicalEvent::Ext { .. }
        | CanonicalEvent::Unknown => {}
    }
}

fn fmt_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        if (m - m.round()).abs() < 0.05 {
            format!("{:.0}M", m.round())
        } else {
            format!("{m:.1}M")
        }
    } else if n >= 1_000 {
        let k = n as f64 / 1_000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{:.0}k", k.round())
        } else {
            format!("{k:.1}k")
        }
    } else {
        n.to_string()
    }
}

fn map_tool_kind(kind: &str) -> ToolKind {
    match kind {
        "read" => ToolKind::Read,
        "search" => ToolKind::Search,
        "edit" => ToolKind::Edit,
        "write" => ToolKind::Write,
        "execute" | "shell" | "bash" => ToolKind::Shell,
        "fetch" => ToolKind::Fetch,
        "think" | "plan" => ToolKind::Plan,
        other => ToolKind::from_tool_name(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_protocol::events::{CanonicalEnvelope, PermissionOption, TokenUsage};
    use protoagent_protocol::PermissionScope;

    #[test]
    fn stream_push_routes_acp_envelope_and_formats_compaction() {
        let env = CanonicalEnvelope {
            v: 1,
            proto: "acp".into(),
            ts_ms: 0,
            scope_id: None,
            event: CanonicalEvent::Compaction {
                before_tokens: Some(184_000),
                after_tokens: Some(42_100),
                summary: None,
            },
        };
        let mut line = serde_json::to_string(&env).expect("serialize compaction envelope");
        line.push('\n');
        let mut stream = super::super::Stream::default();
        stream.push(line.as_bytes());
        assert!(matches!(
            &stream.feed.items[..],
            [Item::Notice { text }] if text == "Context compacted · 184k → 42.1k"
        ));
    }

    #[test]
    fn apply_event_folds_core_acp_lifecycle() {
        let mut feed = Feed::default();
        feed.apply_event(
            None,
            &CanonicalEvent::User {
                text: "run tests".into(),
                attachments: vec![],
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::TextDelta {
                text: "Hel".into(),
                message_id: Some("m1".into()),
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::TextDelta {
                text: "lo".into(),
                message_id: Some("m1".into()),
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::ToolCall {
                id: "t1".into(),
                title: "cargo test".into(),
                kind: "execute".into(),
                input: serde_json::json!({"cmd": "cargo test"}),
                locations: vec![],
                patch: None,
                patch_blob: None,
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::ToolUpdate {
                id: "t1".into(),
                status: Some("completed".into()),
                output: Some("ok".into()),
                output_blob: None,
                is_error: false,
                patch: None,
                patch_blob: None,
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::PermissionRequest {
                request_id: "p1".into(),
                tool_call_id: "t1".into(),
                title: "Approve".into(),
                kind: "execute".into(),
                input: serde_json::json!({}),
                patch: None,
                patch_blob: None,
                options: vec![PermissionOption {
                    option_id: "0".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                    scope: PermissionScope::Once,
                }],
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::PermissionResolved {
                request_id: "p1".into(),
                outcome: "0".into(),
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::TurnEnd {
                stop_reason: "end_turn".into(),
                error: None,
                error_kind: None,
                usage: Some(TokenUsage {
                    cost_usd: Some(0.12),
                    ..Default::default()
                }),
            },
        );

        assert!(matches!(&feed.items[0], Item::User { text, .. } if text == "run tests"));
        assert!(matches!(&feed.items[1], Item::Text { text } if text == "Hello"));
        assert!(matches!(
            &feed.items[2],
            Item::Tool { id, kind: ToolKind::Shell, result: Some(r), .. } if id == "t1" && r == "ok"
        ));
        assert!(matches!(
            &feed.items[3],
            Item::Permission { state: PermissionState::Resolved, options, .. }
                if options.len() == 1 && options[0].option_id == "0"
        ));
        assert!(matches!(
            &feed.items[4],
            Item::TurnEnd { cost_usd, error: None } if (*cost_usd - 0.12).abs() < f64::EPSILON
        ));
    }

    #[test]
    fn mixed_transport_apply_for_handles_acp_and_legacy_lines() {
        let mut feed = Feed::default();
        let acp_line = serde_json::to_string(&CanonicalEnvelope::acp(
            1,
            None,
            CanonicalEvent::Notice {
                severity: "info".into(),
                message: "from acp".into(),
            },
        ))
        .expect("serialize acp line");
        let legacy_claude =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"from claude"}]}}"#;

        feed.apply_for(crate::agent::AgentKind::Claude, legacy_claude);
        feed.apply_for(crate::agent::AgentKind::Claude, &acp_line);
        assert!(matches!(&feed.items[0], Item::Text { text } if text == "from claude"));
        assert!(matches!(&feed.items[1], Item::Notice { text } if text == "from acp"));

        // Even Agy (stream-json) replays embedded canonical lines cleanly.
        feed.apply_for(crate::agent::AgentKind::Agy, &acp_line);
        assert!(matches!(&feed.items[2], Item::Notice { text } if text == "from acp"));
    }

    #[test]
    fn turn_replace_drops_interrupted_user_item_so_replay_does_not_duplicate() {
        let mut feed = Feed::default();
        feed.apply_event(
            None,
            &CanonicalEvent::User {
                text: "q1".into(),
                attachments: vec![],
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::TextDelta {
                text: "a1".into(),
                message_id: None,
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::TurnEnd {
                stop_reason: "end_turn".into(),
                error: None,
                error_kind: None,
                usage: None,
            },
        );
        // Partial interrupted turn 2.
        feed.apply_event(
            None,
            &CanonicalEvent::User {
                text: "q2".into(),
                attachments: vec![],
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::TextDelta {
                text: "half".into(),
                message_id: None,
            },
        );

        feed.apply_event(None, &CanonicalEvent::TurnReplace { turn_idx: 1 });
        feed.apply_event(
            None,
            &CanonicalEvent::User {
                text: "q2".into(),
                attachments: vec![],
            },
        );
        feed.apply_event(
            None,
            &CanonicalEvent::TextDelta {
                text: "full".into(),
                message_id: None,
            },
        );

        let q2_count = feed
            .items
            .iter()
            .filter(|it| matches!(it, Item::User { text, .. } if text == "q2"))
            .count();
        assert_eq!(q2_count, 1, "items: {:?}", feed.items);
        assert!(feed
            .items
            .iter()
            .any(|it| matches!(it, Item::Text { text } if text == "full")));
        assert!(!feed
            .items
            .iter()
            .any(|it| matches!(it, Item::Text { text } if text == "half")));
    }

    #[test]
    fn nested_proto_acp_in_legacy_tool_input_is_not_swallowed() {
        // Real unescaped nested object containing `"proto":"acp"` (would match a substring check).
        let nested_tool = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu1","name":"Write","input":{"proto":"acp","event":"notice","data":{"severity":"info","message":"nested"}}}]}}"#;
        assert!(nested_tool.contains(r#""proto":"acp""#));
        assert!(!is_acp_line(nested_tool));

        let mut feed_for = Feed::default();
        feed_for.apply_for(crate::agent::AgentKind::Claude, nested_tool);
        assert!(matches!(
            &feed_for.items[..],
            [Item::Tool { id, name, .. }] if id == "tu1" && name == "Write"
        ));

        let mut feed_sniff = Feed::default();
        feed_sniff.apply(nested_tool);
        assert!(matches!(
            &feed_sniff.items[..],
            [Item::Tool { id, name, .. }] if id == "tu1" && name == "Write"
        ));
    }
}
