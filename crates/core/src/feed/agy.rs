//! The agy CLI's stream-json (`{"event": "init" | "step_update" | "result", …}`) folded into
//! feed items. Shapes from a live `agy --output-format stream-json` run (agy 1.5.29): text comes
//! as `text_delta`s of an `agent_response` step, a tool as a `tool` step going ACTIVE → DONE,
//! with no output of its own. agy does not echo the user's messages; the daemon does, in the
//! line format protoagent writes to agy's stdin (`{"event": "user", "message": {"content"}}`).

use super::{Feed, Item};
use serde_json::Value;

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Folds one agy event in; an event it does not know is kept raw, as for Claude.
pub(super) fn apply(feed: &mut Feed, ev: &Value, line: &str) {
    match ev["event"].as_str().unwrap_or_default() {
        "init" => {
            feed.permission_mode = s(&ev["init"]["permission_mode"]);
            let cwd = s(&ev["init"]["cwd"]);
            if !cwd.is_empty() {
                feed.cwd = cwd;
            }
        }
        "user" => feed.items.push(Item::User {
            text: s(&ev["message"]["content"]),
            uuid: String::new(),
        }),
        "step_update" => step(feed, &ev["step_update"]),
        "result" => {
            let r = &ev["result"];
            feed.partial.clear();
            let u = &r["usage"];
            let used = u["input_tokens"].as_u64().unwrap_or(0);
            if used > 0 {
                feed.context = used;
            }
            let status = s(&r["status"]);
            feed.items.push(Item::TurnEnd {
                // agy reports tokens, not money
                cost_usd: 0.0,
                error: (status != "SUCCESS").then(|| status.to_lowercase()),
            });
        }
        _ => feed.items.push(Item::Unknown(line.to_string())),
    }
}

fn step(feed: &mut Feed, u: &Value) {
    let state = u["state"].as_str().unwrap_or_default();
    match u["step_type"].as_str().unwrap_or_default() {
        "agent_response" => {
            if let Some(d) = u["text_delta"].as_str() {
                feed.partial.push_str(d);
            }
            if state == "DONE" {
                let text = std::mem::take(&mut feed.partial);
                let text = text.trim_end();
                if !text.is_empty() {
                    feed.items.push(Item::Text { text: text.into() });
                }
            }
        }
        "tool" => {
            let id = format!("step-{}", u["step_index"]);
            // ACTIVE runs; DONE succeeded; any other end state is shown as a failure
            let (result, is_error) = match state {
                "ACTIVE" | "PENDING" => (None, false),
                "DONE" => (Some(String::new()), false),
                other => (Some(other.to_lowercase()), true),
            };
            let call = Item::Tool {
                id: id.clone(),
                name: s(&u["tool_name"]),
                input: u["tool_info"]["parameters"].clone(),
                result,
                is_error,
                patch: Vec::new(),
                substeps: Vec::new(),
            };
            let open = feed
                .items
                .iter_mut()
                .rev()
                .find(|i| matches!(i, Item::Tool { id: t, .. } if *t == id));
            match open {
                Some(item) => *item = call,
                None => feed.items.push(call),
            }
        }
        // `user_input` carries no text (the daemon's echo does), the rest nothing to show
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Feed, Item};

    /// A live run, trimmed: the daemon's echo, a write_file call and a streamed answer.
    #[test]
    fn an_agy_turn_becomes_items() {
        let f = Feed::from_lines([
            r#"{"event": "init", "conversation_id": "c", "init": {"cwd": "/w", "tools": [], "permission_mode": "request-review"}}"#,
            r#"{"event":"user","message":{"content":"Create t.txt"}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 0, "state": "DONE", "step_type": "user_input"}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 2, "state": "ACTIVE", "step_type": "tool", "tool_name": "write_file", "tool_info": {"name": "write_file", "parameters": {"Path": "/w/t.txt"}}}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 2, "state": "DONE", "step_type": "tool", "tool_name": "write_file", "tool_info": {"name": "write_file", "parameters": {"Path": "/w/t.txt"}}}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 3, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "Created t.txt"}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 3, "state": "DONE", "step_type": "agent_response", "text_delta": "\n"}}"#,
            r#"{"event":"result","result":{"status":"SUCCESS","usage":{"input_tokens":12134}}}"#,
        ]);
        assert_eq!(f.permission_mode, "request-review");
        assert_eq!(f.context, 12134);
        assert!(f.partial.is_empty());
        assert_eq!(
            f.items,
            [
                Item::User {
                    text: "Create t.txt".into(),
                    uuid: String::new()
                },
                Item::Tool {
                    id: "step-2".into(),
                    name: "write_file".into(),
                    input: serde_json::json!({"Path": "/w/t.txt"}),
                    result: Some(String::new()),
                    is_error: false,
                    patch: Vec::new(),
                    substeps: Vec::new(),
                },
                Item::Text {
                    text: "Created t.txt".into()
                },
                Item::TurnEnd {
                    cost_usd: 0.0,
                    error: None
                },
            ]
        );
    }

    /// While a response streams, its text is the partial one; nothing is pushed yet.
    #[test]
    fn a_streaming_agy_answer_is_partial() {
        let f = Feed::from_lines([
            r#"{"event": "step_update", "step_update": {"step_index": 1, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "Wor"}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 1, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "king"}}"#,
        ]);
        assert_eq!(f.partial, "Working");
        assert!(f.items.is_empty());
    }
}
