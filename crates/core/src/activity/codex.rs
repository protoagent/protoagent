//! Activity parser for OpenAI Codex CLI rollout JSONL transcripts
//! (`~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<id>.jsonl`).

use super::{Activity, LinkedPr, ModelUsage, Origin, Step, Turn, Usage};
use crate::command_tracker::CommandTracker;
use crate::detect::clean_prompt;
use crate::extract::{
    codex_message_text, codex_output_failed, codex_running_session_id, codex_session_id,
    codex_shell_cmd, gh_target,
};
use serde_json::Value;

#[derive(Debug, Clone)]
struct PendingShell {
    turn_idx: usize,
    step_idx: usize,
    started: String,
    cmd: String,
}

#[derive(Debug, Clone)]
enum PendingCodexCall {
    Shell(PendingShell),
    SessionStdin { sid: String },
}

fn push_explore(steps: &mut Vec<Step>, label: String) {
    if let Some(Step::Explore { calls, files }) = steps.last_mut() {
        *calls += 1;
        if !label.is_empty() && !files.contains(&label) && files.len() < 8 {
            files.push(label);
        }
        return;
    }
    let files = if label.is_empty() {
        Vec::new()
    } else {
        vec![label]
    };
    steps.push(Step::Explore { calls: 1, files });
}

fn push_edit(steps: &mut Vec<Step>, file: String, added: usize, removed: usize, created: bool) {
    if let Some(Step::Edit {
        file: prev,
        added: a,
        removed: r,
        ..
    }) = steps.last_mut()
    {
        if *prev == file {
            *a += added;
            *r += removed;
            return;
        }
    }
    steps.push(Step::Edit {
        file,
        added,
        removed,
        created,
    });
}

fn resolve_path(cwd: &str, rel: &str) -> String {
    let rel = rel.trim().trim_start_matches("./");
    if rel.starts_with('/') || cwd.is_empty() {
        rel.to_string()
    } else {
        format!("{}/{}", cwd.trim_end_matches('/'), rel)
    }
}

fn parse_patch_edits(
    raw_args: &str,
    args_val: &Value,
    cwd: &str,
) -> Vec<(String, usize, usize, bool)> {
    let parsed;
    let patch_text = if let Some(s) = args_val["patch"]
        .as_str()
        .or_else(|| args_val["input"].as_str())
    {
        s
    } else if let Ok(v) = serde_json::from_str::<Value>(raw_args) {
        parsed = v;
        parsed["patch"]
            .as_str()
            .or_else(|| parsed["input"].as_str())
            .unwrap_or(raw_args)
    } else {
        raw_args
    };

    let mut out: Vec<(String, usize, usize, bool)> = Vec::new();
    let mut cur: Option<(String, usize, usize, bool)> = None;
    for line in patch_text.lines() {
        if let Some(r) = line.strip_prefix("*** Add File: ") {
            if let Some(done) = cur.take() {
                out.push(done);
            }
            let r = r.trim();
            if !r.is_empty() {
                cur = Some((resolve_path(cwd, r), 0, 0, true));
            }
        } else if let Some(r) = line.strip_prefix("*** Update File: ") {
            if let Some(done) = cur.take() {
                out.push(done);
            }
            let r = r.trim();
            if !r.is_empty() {
                cur = Some((resolve_path(cwd, r), 0, 0, false));
            }
        } else if let Some(r) = line.strip_prefix("*** Delete File: ") {
            if let Some(done) = cur.take() {
                out.push(done);
            }
            let r = r.trim();
            if !r.is_empty() {
                cur = Some((resolve_path(cwd, r), 0, 0, false));
            }
        } else if line.starts_with("*** ") {
            if let Some(done) = cur.take() {
                out.push(done);
            }
        } else if let Some((_, added, removed, _)) = cur.as_mut() {
            if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
                continue;
            }
            if line.starts_with('+') {
                *added += 1;
            } else if line.starts_with('-') {
                *removed += 1;
            }
        }
    }
    if let Some(done) = cur.take() {
        out.push(done);
    }
    out
}

fn pr_from_cmd(cmd: &str, output: &str) -> Option<(u64, String, String)> {
    let action = if cmd.contains("gh pr create") {
        "created"
    } else if cmd.contains("gh pr merge") {
        "merged"
    } else {
        return None;
    };
    let (number, url) = output.split_whitespace().find_map(|w| {
        let w = w.trim_end_matches(['.', ',', ';', ')', '"', '\'']);
        let (kind, base) = gh_target(w)?;
        if kind != "pr" {
            return None;
        }
        let number: u64 = base.rsplit('/').next()?.parse().ok()?;
        Some((number, base))
    })?;
    Some((number, url, action.to_string()))
}

fn push_turn(turns: &mut Vec<Turn>, last_at: &mut Vec<String>, msg: &str, at: String) {
    let from = if msg.starts_with('/') {
        Origin::Command
    } else {
        Origin::Person
    };
    turns.push(Turn {
        from,
        text: super::clip(msg),
        at: at.clone(),
        steps: Vec::new(),
        answer: None,
        secs: 0,
        input: 0,
        output: 0,
    });
    last_at.push(at);
}

fn first_url(raw_args: &str, args_val: &Value) -> Option<String> {
    let parsed;
    let obj = if args_val.is_object() {
        args_val
    } else {
        parsed = serde_json::from_str::<Value>(raw_args).ok()?;
        &parsed
    };
    obj["url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn agent_label(raw_args: &str, args_val: &Value, fallback: &str) -> String {
    let parsed;
    let obj = if args_val.is_object() {
        args_val
    } else if let Ok(v) = serde_json::from_str::<Value>(raw_args) {
        parsed = v;
        &parsed
    } else {
        return super::clip(fallback);
    };
    obj["description"]
        .as_str()
        .or_else(|| obj["prompt"].as_str())
        .or_else(|| obj["task"].as_str())
        .filter(|s| !s.trim().is_empty())
        .map(super::clip)
        .unwrap_or_else(|| super::clip(fallback))
}

fn complete_shell(
    turns: &mut [Turn],
    prs: &mut Vec<LinkedPr>,
    shell: &PendingShell,
    output: &str,
    ts: &str,
) {
    let failed = codex_output_failed(output);
    let secs = super::secs_between(&shell.started, ts);
    let Some(turn) = turns.get_mut(shell.turn_idx) else {
        return;
    };
    if let Some(Step::Command {
        secs: st_secs,
        failed: st_failed,
        ..
    }) = turn.steps.get_mut(shell.step_idx)
    {
        *st_secs = secs;
        *st_failed = failed;
    }
    if !failed {
        if let Some((number, url, action)) = pr_from_cmd(&shell.cmd, output) {
            turn.steps.push(Step::Pr {
                number,
                url: url.clone(),
                action,
            });
            if !prs.iter().any(|p| p.number == number) {
                prs.push(LinkedPr { number, url });
            }
        }
    }
}

/// Parses an OpenAI Codex rollout JSONL transcript into the shared [`Activity`] feed.
pub fn read(data: &str) -> Activity {
    // Prefer `event_msg/user_message` when present (matches `detect::codex` and avoids
    // double-counting turns when rollouts also emit `response_item/message` user copies).
    let use_event_user = data
        .lines()
        .any(|l| l.contains("\"event_msg\"") && l.contains("\"user_message\""));

    let mut turns: Vec<Turn> = Vec::new();
    let mut last_at: Vec<String> = Vec::new();
    let mut usage = Usage::default();
    let mut prev_total_in = 0u64;
    let mut prev_total_out = 0u64;
    let mut latest_context = 0u64;
    let mut latest_model = String::new();
    let mut permission_mode = String::new();
    let mut prs: Vec<LinkedPr> = Vec::new();
    let mut cwd = String::new();
    let mut cmds: CommandTracker<PendingCodexCall> = CommandTracker::new();

    for line in data.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let ts = v["timestamp"].as_str().unwrap_or_default().to_string();
        let p = &v["payload"];
        match v["type"].as_str() {
            Some("session_meta") => {
                if let Some(c) = p["cwd"].as_str().filter(|s| !s.is_empty()) {
                    cwd = c.to_string();
                }
                if let Some(m) = p["model"].as_str().filter(|s| !s.is_empty()) {
                    latest_model = m.to_string();
                }
            }
            Some("turn_context") => {
                if let Some(m) = p["model"].as_str().filter(|s| !s.is_empty()) {
                    latest_model = m.to_string();
                }
                if let Some(ap) = p["approval_policy"].as_str().filter(|s| !s.is_empty()) {
                    permission_mode = ap.to_string();
                }
            }
            Some("event_msg") => match p["type"].as_str() {
                Some("user_message") if use_event_user => {
                    if let Some(msg) = p["message"].as_str().and_then(clean_prompt) {
                        push_turn(&mut turns, &mut last_at, msg, ts);
                    }
                }
                Some("agent_message") => {
                    if let Some(msg) = p["message"].as_str().filter(|s| !s.trim().is_empty()) {
                        if let Some(turn_idx) = turns.len().checked_sub(1) {
                            turns[turn_idx].answer = Some(super::clip(msg));
                            if !ts.is_empty() {
                                last_at[turn_idx] = ts;
                            }
                        }
                    }
                }
                Some("token_count") => {
                    let info = &p["info"];
                    let total = &info["total_token_usage"];
                    let last = &info["last_token_usage"];
                    let mut turn_in_delta = 0u64;
                    let mut turn_out_delta = 0u64;

                    if total.is_object() {
                        let tot_in = total["input_tokens"].as_u64().unwrap_or(0);
                        let cached = total["cached_input_tokens"].as_u64().unwrap_or(0);
                        let tot_out = total["output_tokens"].as_u64().unwrap_or(0);
                        usage.input = tot_in.saturating_sub(cached);
                        usage.cache_read = cached;
                        usage.output = tot_out;
                        if tot_in >= prev_total_in {
                            turn_in_delta = tot_in - prev_total_in;
                            prev_total_in = tot_in;
                        }
                        if tot_out >= prev_total_out {
                            turn_out_delta = tot_out - prev_total_out;
                            prev_total_out = tot_out;
                        }
                    }
                    if last.is_object() {
                        let last_in = last["input_tokens"].as_u64().unwrap_or(0);
                        let last_out = last["output_tokens"].as_u64().unwrap_or(0);
                        if last_in > 0 {
                            latest_context = last_in;
                        }
                        if !total.is_object() {
                            turn_in_delta = last_in;
                            turn_out_delta = last_out;
                        }
                    }
                    if let Some(turn) = turns.last_mut() {
                        turn.input = turn.input.saturating_add(turn_in_delta);
                        turn.output = turn.output.saturating_add(turn_out_delta);
                    }
                }
                _ => {}
            },
            Some("response_item") => match p["type"].as_str() {
                Some("message") => match p["role"].as_str() {
                    Some("user") if !use_event_user => {
                        if let Some(msg) = codex_message_text(&p["content"]) {
                            if let Some(clean) = clean_prompt(&msg) {
                                push_turn(&mut turns, &mut last_at, clean, ts);
                            }
                        }
                    }
                    Some("assistant") => {
                        if let Some(text) = codex_message_text(&p["content"]) {
                            if let Some(turn_idx) = turns.len().checked_sub(1) {
                                turns[turn_idx].answer = Some(super::clip(&text));
                                if !ts.is_empty() {
                                    last_at[turn_idx] = ts;
                                }
                            }
                        }
                    }
                    _ => {}
                },
                Some("function_call" | "custom_tool_call") => {
                    let Some(turn_idx) = turns.len().checked_sub(1) else {
                        continue;
                    };
                    turns[turn_idx].answer = None;
                    if !ts.is_empty() {
                        last_at[turn_idx] = ts.clone();
                    }
                    let name = p["name"].as_str().unwrap_or_default();
                    let call_id = p["call_id"].as_str().unwrap_or_default();
                    let raw_args = p["arguments"]
                        .as_str()
                        .or_else(|| p["input"].as_str())
                        .unwrap_or_default();
                    if name == "apply_patch" {
                        for (file, added, removed, created) in
                            parse_patch_edits(raw_args, &p["arguments"], &cwd)
                        {
                            push_edit(&mut turns[turn_idx].steps, file, added, removed, created);
                        }
                    } else if matches!(name, "shell" | "exec_command" | "shell_command") {
                        if let Some(cmd) = codex_shell_cmd(raw_args, &p["arguments"]) {
                            if super::read_only(&cmd) {
                                push_explore(&mut turns[turn_idx].steps, super::clip(&cmd));
                            } else {
                                let step_idx = turns[turn_idx].steps.len();
                                turns[turn_idx].steps.push(Step::Command {
                                    text: super::clip(&cmd),
                                    secs: None,
                                    failed: false,
                                });
                                if !call_id.is_empty() {
                                    cmds.insert(
                                        call_id,
                                        PendingCodexCall::Shell(PendingShell {
                                            turn_idx,
                                            step_idx,
                                            started: ts,
                                            cmd,
                                        }),
                                    );
                                }
                            }
                        }
                    } else if name == "write_stdin" && !call_id.is_empty() {
                        if let Some(sid) = codex_session_id(raw_args, &p["arguments"]) {
                            cmds.insert(call_id, PendingCodexCall::SessionStdin { sid });
                        }
                    } else if matches!(name, "web_search" | "web_search_call") {
                        if let Some(url) = first_url(raw_args, &p["arguments"]) {
                            turns[turn_idx].steps.push(Step::Fetch { url });
                        } else {
                            push_explore(&mut turns[turn_idx].steps, "web search".to_string());
                        }
                    } else if matches!(name, "spawn_agent" | "subagent") {
                        let text = agent_label(raw_args, &p["arguments"], name);
                        turns[turn_idx].steps.push(Step::Agent { text });
                    }
                }
                Some("function_call_output" | "custom_tool_call_output") => {
                    if let Some(turn_idx) = turns.len().checked_sub(1) {
                        if !ts.is_empty() {
                            last_at[turn_idx] = ts.clone();
                        }
                    }
                    let call_id = p["call_id"].as_str().unwrap_or_default();
                    let output = p["output"].as_str().unwrap_or_default();
                    if let Some(sid) = codex_running_session_id(output) {
                        cmds.defer(call_id, sid);
                    } else if let Some(call) = cmds.complete(call_id) {
                        match call {
                            PendingCodexCall::Shell(shell) => {
                                complete_shell(&mut turns, &mut prs, &shell, output, &ts);
                            }
                            PendingCodexCall::SessionStdin { sid } => {
                                let finished = output.contains("Process exited with code ");
                                let bg = if finished {
                                    cmds.complete_deferred(&sid)
                                } else {
                                    cmds.peek_deferred(&sid).cloned()
                                };
                                if let Some(PendingCodexCall::Shell(shell)) = bg {
                                    complete_shell(&mut turns, &mut prs, &shell, output, &ts);
                                }
                            }
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    for (turn, end) in turns.iter_mut().zip(last_at.iter()) {
        turn.secs = super::secs_between(&turn.at, end).unwrap_or(0);
    }
    let models = if !latest_model.is_empty() && (usage.input_total() > 0 || usage.output > 0) {
        vec![ModelUsage {
            name: latest_model.clone(),
            cost_usd: 0.0,
            input: usage.input_total(),
            output: usage.output,
        }]
    } else {
        Vec::new()
    };

    Activity {
        turns,
        usage,
        models,
        context: latest_context,
        model: latest_model,
        permission_mode,
        prs,
        ..Activity::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentKind;
    use serde_json::json;

    #[test]
    fn reads_codex_rollout_turns_steps_edits_usage_and_digest() {
        let lines = [
            json!({
                "timestamp": "2026-12-01T10:00:00Z",
                "type": "session_meta",
                "payload": {"id": "sess-1", "cwd": "/repo"}
            }),
            json!({
                "timestamp": "2026-12-01T10:00:01Z",
                "type": "turn_context",
                "payload": {"model": "o3-codex", "approval_policy": "on-request"}
            }),
            json!({
                "timestamp": "2026-12-01T10:00:02Z",
                "type": "event_msg",
                "payload": {"type": "user_message", "message": "Fix lib.rs\nand run tests"}
            }),
            // Duplicate user copy emitted by Codex must not create a second turn.
            json!({
                "timestamp": "2026-12-01T10:00:02Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Fix lib.rs\nand run tests"}]
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:03Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "shell",
                    "call_id": "c1",
                    "arguments": r#"{"command":"cat src/lib.rs"}"#
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:04Z",
                "type": "response_item",
                "payload": {
                    "type": "custom_tool_call",
                    "name": "apply_patch",
                    "call_id": "c2",
                    "input": "*** Begin Patch\n*** Update File: src/lib.rs\n@@ -1,1 +1,2 @@\n-old\n+new\n+extra\n*** End Patch"
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:05Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "exec_command",
                    "call_id": "c3",
                    "arguments": r#"{"cmd":"cargo test"}"#
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:10Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "c3",
                    "output": "Process exited with code 0\ntest result: ok."
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:11Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 1200,
                            "cached_input_tokens": 200,
                            "output_tokens": 300
                        },
                        "last_token_usage": {
                            "input_tokens": 500,
                            "output_tokens": 100
                        }
                    }
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:12Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Fixed and tests pass."}]
                }
            }),
        ];
        let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
        let act = crate::activity::read_for(AgentKind::Codex, &data);
        assert_eq!(act.turns.len(), 1);
        let t = &act.turns[0];
        assert_eq!(t.from, Origin::Person);
        assert_eq!(t.text, "Fix lib.rs");
        assert_eq!(t.answer.as_deref(), Some("Fixed and tests pass."));
        assert_eq!(t.secs, 10);
        assert_eq!(t.input, 1200);
        assert_eq!(t.output, 300);
        assert_eq!(act.model, "o3-codex");
        assert_eq!(act.permission_mode, "on-request");
        assert_eq!(act.context, 500);
        assert_eq!(act.usage.input, 1000);
        assert_eq!(act.usage.cache_read, 200);
        assert_eq!(act.usage.output, 300);
        assert_eq!(act.models.len(), 1);
        assert!(matches!(
            &t.steps[0],
            Step::Explore { calls: 1, files } if files == &["cat src/lib.rs"]
        ));
        assert!(matches!(
            &t.steps[1],
            Step::Edit { file, added: 2, removed: 1, created: false } if file == "/repo/src/lib.rs"
        ));
        assert!(matches!(
            &t.steps[2],
            Step::Command { text, secs: Some(5), failed: false } if text == "cargo test"
        ));
        assert!(!crate::summary::digest(&act).is_empty());
    }

    #[test]
    fn falls_back_to_response_item_user_messages_without_event_msg() {
        let lines = [
            json!({
                "timestamp": "2026-12-01T10:00:00Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "text", "text": "<environment_context>skip</environment_context>"}]
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:01Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "text", "text": "Summarize changes"}]
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:03Z",
                "type": "event_msg",
                "payload": {"type": "agent_message", "message": "All clean."}
            }),
        ];
        let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
        let act = crate::activity::read_for(AgentKind::Codex, &data);
        assert_eq!(act.turns.len(), 1);
        assert_eq!(act.turns[0].text, "Summarize changes");
        assert_eq!(act.turns[0].answer.as_deref(), Some("All clean."));
        assert_eq!(act.turns[0].secs, 2);
    }

    #[test]
    fn read_for_returns_empty_for_opencode_and_generic() {
        let data = r#"{"type":"user","message":{"content":"hello"}}"#;
        assert_eq!(
            crate::activity::read_for(AgentKind::Opencode, data),
            Activity::default()
        );
        assert_eq!(
            crate::activity::read_for(AgentKind::Generic, data),
            Activity::default()
        );
    }

    #[test]
    fn duplicate_token_count_does_not_double_count_turn_usage() {
        let tc = json!({
            "timestamp": "2026-12-01T10:00:02Z",
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": {
                        "input_tokens": 500,
                        "cached_input_tokens": 100,
                        "output_tokens": 80
                    },
                    "last_token_usage": {
                        "input_tokens": 500,
                        "output_tokens": 80
                    }
                }
            }
        });
        let lines = [
            json!({
                "timestamp": "2026-12-01T10:00:01Z",
                "type": "event_msg",
                "payload": {"type": "user_message", "message": "Hi"}
            }),
            tc.clone(),
            tc,
        ];
        let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
        let act = crate::activity::read_for(AgentKind::Codex, &data);
        assert_eq!(act.turns[0].input, 500);
        assert_eq!(act.turns[0].output, 80);
    }
}
