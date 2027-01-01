//! The agy CLI's stream-json (`{"event": "init" | "step_update" | "result", …}`) folded into
//! feed items. Shapes from live `agy --output-format stream-json` runs (agy 1.5.29+): text comes
//! as `text_delta`s of an `agent_response` step, a tool as a `tool` step going ACTIVE → DONE.
//! agy does not echo the user's messages; the daemon does, in the line format protoagent writes
//! to agy's stdin (`{"event": "user", "message": {"content"}}`).

use super::{Feed, Item, LivePhase, McpServer};
use crate::pricing::PricingCatalog;
use protoagent_protocol::events::TokenUsage;
use serde_json::{Map, Value};

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Strip an optional extra JSON string quoting layer that agy uses on some tool parameters.
fn unquote(v: &Value) -> Option<String> {
    let raw = v.as_str()?;
    Some(serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_string()))
}

/// Folds one agy event in; an event it does not know is kept raw, as for Claude.
pub(crate) fn apply(feed: &mut Feed, ev: &Value, line: &str) {
    match ev["event"].as_str().unwrap_or_default() {
        "init" => {
            let init = &ev["init"];
            feed.permission_mode = s(&init["permission_mode"]);
            let cwd = s(&init["cwd"]);
            if !cwd.is_empty() {
                feed.cwd = cwd;
            }
            let model = s(&init["model"]);
            if !model.is_empty() {
                feed.model = model;
            }
            let mut cmds: Vec<String> = Vec::new();
            for key in ["slash_commands", "skills"] {
                for v in init[key].as_array().into_iter().flatten() {
                    if let Some(name) = v.as_str().filter(|c| !c.is_empty()) {
                        let clean = name.trim_start_matches('/').to_string();
                        if !cmds.iter().any(|c| c == &clean) {
                            cmds.push(clean);
                        }
                    }
                }
            }
            if !cmds.is_empty() {
                feed.slash_commands = cmds;
            }
            let mcps: Vec<McpServer> = init["mcp_servers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| {
                    let name = s(&m["name"]);
                    (!name.is_empty()).then(|| McpServer {
                        name,
                        status: s(&m["status"]),
                    })
                })
                .collect();
            if !mcps.is_empty() {
                feed.mcp_servers = mcps;
            }
        }
        "user" => {
            feed.prompt_suggestion = None;
            let raw = ev["message"]["content"].as_str().unwrap_or_default();
            let (text, attachments) = super::extract_attached_lines(raw);
            feed.push_item(Item::User {
                text: text.to_string(),
                uuid: String::new(),
                attachments,
            });
        }
        "step_update" => step(feed, &ev["step_update"]),
        "result" => {
            let r = &ev["result"];
            feed.partial.clear();
            feed.live = LivePhase::Idle;
            let u = &r["usage"];
            let input_tokens = u["input_tokens"].as_u64().unwrap_or(0);
            let cache_read_tokens = u["cache_read_tokens"].as_u64().unwrap_or(0);
            let output_tokens = u["output_tokens"].as_u64().unwrap_or(0);
            let used = input_tokens + cache_read_tokens;
            if used > 0 {
                feed.context = used;
            }
            if let Some(win) = u["context_window"]
                .as_u64()
                .or_else(|| r["context_window"].as_u64())
                .filter(|&w| w > 0)
            {
                feed.context_window = win;
            }
            let model = r["model"]
                .as_str()
                .or_else(|| ev["model"].as_str())
                .or_else(|| (!feed.model.is_empty()).then_some(feed.model.as_str()));
            let cost_usd = r["total_cost_usd"]
                .as_f64()
                .filter(|c| c.is_finite() && *c > 0.0)
                .unwrap_or_else(|| {
                    if let (Some(model), true) = (
                        model,
                        input_tokens > 0 || cache_read_tokens > 0 || output_tokens > 0,
                    ) {
                        let usage = TokenUsage {
                            uncached_input_tokens: input_tokens,
                            cache_read_tokens,
                            output_tokens,
                            ..Default::default()
                        };
                        PricingCatalog::default()
                            .estimate_usd(model, &usage)
                            .unwrap_or(0.0)
                    } else {
                        0.0
                    }
                });
            let status = s(&r["status"]);
            feed.push_item(Item::TurnEnd {
                cost_usd,
                error: (status != "SUCCESS").then(|| status.to_lowercase()),
                error_kind: None,
            });
        }
        _ => feed.push_item(Item::Unknown(line.to_string())),
    }
}

/// Normalize agy's PascalCase tool parameters onto canonical lowercase keys (`file_path`,
/// `command`, `old_string`, `new_string`, `edits`, `content`, `pattern`, `url`, `description`)
/// while preserving all original keys so diff cards, Bash highlighting, and summaries work
/// identically across Claude and agy.
fn normalize_params(params: &Value) -> Value {
    let Some(obj) = params.as_object() else {
        return params.clone();
    };
    let mut out: Map<String, Value> = obj.clone();
    let copy_str = |out: &mut Map<String, Value>, dst: &str, srcs: &[&str]| {
        if out.contains_key(dst) {
            return;
        }
        for k in srcs {
            if let Some(val) = obj.get(*k).and_then(unquote).filter(|v| !v.is_empty()) {
                out.insert(dst.to_string(), Value::String(val));
                return;
            }
        }
    };
    copy_str(
        &mut out,
        "file_path",
        &["Path", "TargetFile", "SearchPath", "DirectoryPath"],
    );
    copy_str(&mut out, "command", &["CommandLine"]);
    copy_str(&mut out, "old_string", &["Target"]);
    copy_str(&mut out, "new_string", &["Replacement"]);
    copy_str(&mut out, "content", &["Content", "CodeContent"]);
    copy_str(&mut out, "pattern", &["Query", "query", "Pattern"]);
    copy_str(&mut out, "url", &["Url", "url"]);
    copy_str(&mut out, "description", &["Role", "toolSummary", "Prompt"]);
    if !out.contains_key("edits") {
        if let Some(arr) = obj.get("Edits").and_then(Value::as_array) {
            let mapped: Vec<Value> = arr
                .iter()
                .map(|e| {
                    serde_json::json!({
                        "old_string": e.get("Target").and_then(unquote).unwrap_or_default(),
                        "new_string": e.get("Replacement").and_then(unquote).unwrap_or_default(),
                    })
                })
                .collect();
            if !mapped.is_empty() {
                out.insert("edits".to_string(), Value::Array(mapped));
            }
        }
    }
    Value::Object(out)
}

fn step(feed: &mut Feed, u: &Value) {
    let state = u["state"].as_str().unwrap_or_default();
    match u["step_type"].as_str().unwrap_or_default() {
        "thinking" | "thought" => {
            if state == "DONE" {
                feed.live = LivePhase::Idle;
                let text = u["text"]
                    .as_str()
                    .or_else(|| u["thought"].as_str())
                    .or_else(|| u["thinking"].as_str())
                    .unwrap_or_default()
                    .trim();
                if !text.is_empty() {
                    feed.push_item(Item::Thinking {
                        text: text.to_string(),
                        scope_id: None,
                    });
                }
            } else {
                let prev = match feed.live {
                    LivePhase::Thinking { tokens } => tokens,
                    _ => 0,
                };
                let delta = u["thinking_delta"]
                    .as_str()
                    .or_else(|| u["text_delta"].as_str())
                    .unwrap_or_default();
                let tokens = prev + (delta.len() as u64).div_ceil(4);
                feed.live = LivePhase::Thinking { tokens };
            }
        }
        "agent_response" => {
            if let Some(td) = u["thinking_delta"].as_str().filter(|s| !s.is_empty()) {
                let prev = match feed.live {
                    LivePhase::Thinking { tokens } => tokens,
                    _ => 0,
                };
                feed.live = LivePhase::Thinking {
                    tokens: prev + (td.len() as u64).div_ceil(4),
                };
            }
            if let Some(d) = u["text_delta"].as_str() {
                if !d.is_empty() {
                    feed.live = LivePhase::Idle;
                }
                feed.partial.push_str(d);
            }
            if state == "DONE" {
                feed.live = LivePhase::Idle;
                let text = std::mem::take(&mut feed.partial);
                let text = text.trim_end();
                if !text.is_empty() {
                    feed.push_item(Item::Text {
                        text: text.into(),
                        scope_id: None,
                    });
                }
            }
        }
        "tool" => {
            let id = format!("step-{}", u["step_index"]);
            let tool_name = s(&u["tool_name"]);
            let output = u["result"]
                .as_str()
                .or_else(|| u["output"].as_str())
                .or_else(|| u["tool_info"]["output"].as_str())
                .or_else(|| u["tool_info"]["result"].as_str())
                .unwrap_or_default()
                .to_string();
            // ACTIVE runs; DONE succeeded; any other end state is shown as a failure
            let (result, is_error) = match state {
                "ACTIVE" | "PENDING" => {
                    if !tool_name.is_empty() {
                        feed.live = LivePhase::ToolInput {
                            name: tool_name.clone(),
                        };
                    }
                    (None, false)
                }
                "DONE" => {
                    feed.live = LivePhase::Idle;
                    (Some(output), false)
                }
                other => {
                    feed.live = LivePhase::Idle;
                    let msg = if output.is_empty() {
                        other.to_lowercase()
                    } else {
                        output
                    };
                    (Some(msg), true)
                }
            };
            let kind = super::ToolKind::from_agy_name(&tool_name);
            let call = Item::Tool {
                id: id.clone(),
                name: tool_name,
                kind,
                input: normalize_params(&u["tool_info"]["parameters"]),
                result,
                is_error,
                patch: Vec::new(),
                substeps: Vec::new(),
                subagent_status: None,
                subagent_task_id: None,
                output_blob: None,
                scope_id: None,
            };
            feed.upsert_tool(&id, call);
        }
        // `user_input` carries no text (the daemon's echo does), the rest nothing to show
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::{diff_lines, Feed, Item, LivePhase};

    /// A live run, trimmed: the daemon's echo, a write_file call and a streamed answer.
    #[test]
    fn an_agy_turn_becomes_items() {
        let f = Feed::from_lines([
            r#"{"event": "init", "conversation_id": "c", "init": {"cwd": "/w", "model": "gemini-3-pro", "tools": [], "permission_mode": "request-review"}}"#,
            r#"{"event":"user","message":{"content":"Create t.txt"}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 0, "state": "DONE", "step_type": "user_input"}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 2, "state": "ACTIVE", "step_type": "tool", "tool_name": "write_file", "tool_info": {"name": "write_file", "parameters": {"Path": "/w/t.txt", "Content": "hello\n"}}}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 2, "state": "DONE", "step_type": "tool", "tool_name": "write_file", "tool_info": {"name": "write_file", "parameters": {"Path": "/w/t.txt", "Content": "hello\n"}}}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 3, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "Created t.txt"}}"#,
            r#"{"event": "step_update", "step_update": {"step_index": 3, "state": "DONE", "step_type": "agent_response", "text_delta": "\n"}}"#,
            r#"{"event":"result","result":{"status":"SUCCESS","usage":{"input_tokens":12134}}}"#,
        ]);
        assert_eq!(f.permission_mode, "request-review");
        assert_eq!(f.model, "gemini-3-pro");
        assert_eq!(f.cwd, "/w");
        assert_eq!(f.context, 12134);
        assert!(f.partial.is_empty());
        assert_eq!(f.live, LivePhase::Idle);
        assert_eq!(f.items.len(), 4);
        let Item::Tool { name, input, .. } = &f.items[1] else {
            panic!("expected tool");
        };
        assert_eq!(name, "write_file");
        assert_eq!(input["file_path"], "/w/t.txt");
        assert_eq!(diff_lines(name, input), [('+', "hello".into())]);
    }

    #[test]
    fn agy_edit_file_and_run_command_normalize_for_diffs_and_bash() {
        let f = Feed::from_lines([
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"tool","tool_name":"edit_file","tool_info":{"parameters":{"Path":"/w/src/lib.rs","Target":"let a = 1;","Replacement":"let a = 2;"}}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"cargo test -p core"}}}}"#,
        ]);
        let Item::Tool { name, input, .. } = &f.items[0] else {
            panic!("expected edit_file");
        };
        assert_eq!(input["file_path"], "/w/src/lib.rs");
        assert_eq!(
            diff_lines(name, input),
            [('-', "let a = 1;".into()), ('+', "let a = 2;".into())]
        );
        let Item::Tool { input, .. } = &f.items[1] else {
            panic!("expected run_command");
        };
        assert_eq!(input["command"], "cargo test -p core");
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

    #[test]
    fn agy_tools_populate_normalized_tool_kind() {
        use super::super::ToolKind;
        let cases = [
            ("edit_file", ToolKind::Edit),
            ("write_file", ToolKind::Write),
            ("run_command", ToolKind::Shell),
            ("read_file", ToolKind::Read),
            ("view_file", ToolKind::Read),
            ("grep_search", ToolKind::Search),
            ("find_by_name", ToolKind::Search),
            ("list_dir", ToolKind::Read),
            ("invoke_subagent", ToolKind::Subagent),
            ("search_web", ToolKind::Search),
            ("read_url_content", ToolKind::Fetch),
            ("unknown_tool", ToolKind::Other),
        ];
        for (idx, (name, expected)) in cases.iter().enumerate() {
            let line = serde_json::json!({
                "event": "step_update",
                "step_update": {
                    "step_index": idx,
                    "state": "DONE",
                    "step_type": "tool",
                    "tool_name": name,
                    "tool_info": { "parameters": {} }
                }
            })
            .to_string();
            let f = Feed::from_lines([line.as_str()]);
            let Item::Tool { kind, .. } = &f.items[0] else {
                panic!("expected Tool for {name}");
            };
            assert_eq!(*kind, *expected, "Agy tool {name}");
        }
    }

    #[test]
    fn agy_result_estimates_cost_usd_from_usage_and_model() {
        let f = Feed::from_lines([
            r#"{"event":"result","result":{"status":"SUCCESS","model":"gemini-pro-orchestrator-neon","usage":{"input_tokens":100000,"cache_read_tokens":50000,"output_tokens":20000}}}"#,
        ]);
        let Some(Item::TurnEnd {
            cost_usd, error, ..
        }) = f.items.last()
        else {
            panic!("expected TurnEnd");
        };
        assert!(error.is_none());
        assert!(*cost_usd > 0.0, "expected estimated cost, got {cost_usd}");
    }
}
