//! Activity parser for OpenAI Codex CLI rollout JSONL transcripts
//! (`~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<id>.jsonl`).

use super::{Activity, LinkedPr, ModelUsage, Origin, Step, Turn, Usage};
use crate::command_tracker::CommandTracker;
use crate::detect::clean_prompt;
use serde_json::Value;

pub(crate) fn codex_shell_cmd(raw_args: &str, args_val: &Value) -> Option<String> {
    let parsed;
    let obj = if args_val.is_object() {
        args_val
    } else {
        parsed = serde_json::from_str::<Value>(raw_args).ok()?;
        &parsed
    };
    if let Some(s) = obj["command"].as_str().or_else(|| obj["cmd"].as_str()) {
        return (!s.is_empty()).then(|| s.to_string());
    }
    if let Some(arr) = obj["command"].as_array() {
        let parts: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
        if !parts.is_empty() {
            return Some(parts.join(" "));
        }
    }
    None
}

pub(crate) fn codex_session_id(raw_args: &str, args_val: &Value) -> Option<String> {
    let parsed;
    let obj = if args_val.is_object() {
        args_val
    } else {
        parsed = serde_json::from_str::<Value>(raw_args).ok()?;
        &parsed
    };
    let val = &obj["session_id"];
    if let Some(n) = val.as_u64() {
        return Some(n.to_string());
    }
    val.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

pub(crate) fn codex_running_session_id(output: &str) -> Option<&str> {
    const MARKER: &str = "running with session ID ";
    output.lines().find_map(|line| {
        let (_, rest) = line.split_once(MARKER)?;
        rest.split_whitespace()
            .next()
            .map(|s| s.trim_end_matches(['.', ',', ')']))
            .filter(|s| !s.is_empty())
    })
}

pub(crate) fn codex_output_failed(output: &str) -> bool {
    if let Ok(v) = serde_json::from_str::<Value>(output) {
        if let Some(code) = v["metadata"]["exit_code"]
            .as_i64()
            .or_else(|| v["exit_code"].as_i64())
        {
            return code != 0;
        }
    }
    output
        .lines()
        .find_map(|l| l.strip_prefix("Process exited with code "))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .is_some_and(|code| code != 0)
}

pub(crate) fn codex_message_text(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_string());
    }
    let arr = content.as_array()?;
    let joined: String = arr
        .iter()
        .filter(|item| matches!(item["type"].as_str(), Some("output_text" | "text")))
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (!joined.trim().is_empty()).then_some(joined)
}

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
        if let Some((number, url, action)) = crate::extract::pr_step_from_shell(&shell.cmd, output)
        {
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

#[derive(Clone)]
struct CodexCore {
    use_event_user: bool,
    turns: Vec<Turn>,
    last_at: Vec<String>,
    usage: Usage,
    prev_total_in: u64,
    prev_total_out: u64,
    latest_context: u64,
    latest_model: String,
    permission_mode: String,
    prs: Vec<LinkedPr>,
    cwd: String,
    cmds: CommandTracker<PendingCodexCall>,
}

impl CodexCore {
    fn new(use_event_user: bool) -> Self {
        Self {
            use_event_user,
            turns: Vec::new(),
            last_at: Vec::new(),
            usage: Usage::default(),
            prev_total_in: 0,
            prev_total_out: 0,
            latest_context: 0,
            latest_model: String::new(),
            permission_mode: String::new(),
            prs: Vec::new(),
            cwd: String::new(),
            cmds: CommandTracker::new(),
        }
    }

    fn feed_line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let ts = v["timestamp"].as_str().unwrap_or_default().to_string();
        let p = &v["payload"];
        match v["type"].as_str() {
            Some("session_meta") => {
                if let Some(c) = p["cwd"].as_str().filter(|s| !s.is_empty()) {
                    self.cwd = c.to_string();
                }
                if let Some(m) = p["model"].as_str().filter(|s| !s.is_empty()) {
                    self.latest_model = m.to_string();
                }
            }
            Some("turn_context") => {
                if let Some(m) = p["model"].as_str().filter(|s| !s.is_empty()) {
                    self.latest_model = m.to_string();
                }
                if let Some(ap) = p["approval_policy"].as_str().filter(|s| !s.is_empty()) {
                    self.permission_mode = ap.to_string();
                }
            }
            Some("event_msg") => match p["type"].as_str() {
                Some("user_message") if self.use_event_user => {
                    if let Some(msg) = p["message"].as_str().and_then(clean_prompt) {
                        push_turn(&mut self.turns, &mut self.last_at, msg, ts);
                    }
                }
                Some("agent_message") => {
                    if let Some(msg) = p["message"].as_str().filter(|s| !s.trim().is_empty()) {
                        if let Some(turn_idx) = self.turns.len().checked_sub(1) {
                            self.turns[turn_idx].answer = Some(super::clip(msg));
                            if !ts.is_empty() {
                                self.last_at[turn_idx] = ts;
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
                        self.usage.input = tot_in.saturating_sub(cached);
                        self.usage.cache_read = cached;
                        self.usage.output = tot_out;
                        if tot_in >= self.prev_total_in {
                            turn_in_delta = tot_in - self.prev_total_in;
                            self.prev_total_in = tot_in;
                        }
                        if tot_out >= self.prev_total_out {
                            turn_out_delta = tot_out - self.prev_total_out;
                            self.prev_total_out = tot_out;
                        }
                    }
                    if last.is_object() {
                        let last_in = last["input_tokens"].as_u64().unwrap_or(0);
                        let last_out = last["output_tokens"].as_u64().unwrap_or(0);
                        if last_in > 0 {
                            self.latest_context = last_in;
                        }
                        if !total.is_object() {
                            turn_in_delta = last_in;
                            turn_out_delta = last_out;
                        }
                    }
                    if let Some(turn) = self.turns.last_mut() {
                        turn.input = turn.input.saturating_add(turn_in_delta);
                        turn.output = turn.output.saturating_add(turn_out_delta);
                    }
                }
                _ => {}
            },
            Some("response_item") => match p["type"].as_str() {
                Some("message") => match p["role"].as_str() {
                    Some("user") if !self.use_event_user => {
                        if let Some(msg) = codex_message_text(&p["content"]) {
                            if let Some(clean) = clean_prompt(&msg) {
                                push_turn(&mut self.turns, &mut self.last_at, clean, ts);
                            }
                        }
                    }
                    Some("assistant") => {
                        if let Some(text) = codex_message_text(&p["content"]) {
                            if let Some(turn_idx) = self.turns.len().checked_sub(1) {
                                self.turns[turn_idx].answer = Some(super::clip(&text));
                                if !ts.is_empty() {
                                    self.last_at[turn_idx] = ts;
                                }
                            }
                        }
                    }
                    _ => {}
                },
                Some("function_call" | "custom_tool_call") => {
                    let Some(turn_idx) = self.turns.len().checked_sub(1) else {
                        return;
                    };
                    self.turns[turn_idx].answer = None;
                    if !ts.is_empty() {
                        self.last_at[turn_idx] = ts.clone();
                    }
                    let name = p["name"].as_str().unwrap_or_default();
                    let call_id = p["call_id"].as_str().unwrap_or_default();
                    let raw_args = p["arguments"]
                        .as_str()
                        .or_else(|| p["input"].as_str())
                        .unwrap_or_default();
                    if name == "apply_patch" {
                        for (file, added, removed, created) in
                            parse_patch_edits(raw_args, &p["arguments"], &self.cwd)
                        {
                            push_edit(
                                &mut self.turns[turn_idx].steps,
                                file,
                                added,
                                removed,
                                created,
                            );
                        }
                    } else if matches!(name, "shell" | "exec_command" | "shell_command") {
                        if let Some(cmd) = codex_shell_cmd(raw_args, &p["arguments"]) {
                            if super::read_only(&cmd) {
                                push_explore(&mut self.turns[turn_idx].steps, super::clip(&cmd));
                            } else {
                                let step_idx = self.turns[turn_idx].steps.len();
                                self.turns[turn_idx].steps.push(Step::Command {
                                    text: super::clip(&cmd),
                                    secs: None,
                                    failed: false,
                                });
                                if !call_id.is_empty() {
                                    self.cmds.insert(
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
                            self.cmds
                                .insert(call_id, PendingCodexCall::SessionStdin { sid });
                        }
                    } else if matches!(name, "web_search" | "web_search_call") {
                        if let Some(url) = first_url(raw_args, &p["arguments"]) {
                            self.turns[turn_idx].steps.push(Step::Fetch { url });
                        } else {
                            push_explore(&mut self.turns[turn_idx].steps, "web search".to_string());
                        }
                    } else if matches!(name, "spawn_agent" | "subagent") {
                        let text = agent_label(raw_args, &p["arguments"], name);
                        self.turns[turn_idx].steps.push(Step::Agent { text });
                    }
                }
                Some("function_call_output" | "custom_tool_call_output") => {
                    if let Some(turn_idx) = self.turns.len().checked_sub(1) {
                        if !ts.is_empty() {
                            self.last_at[turn_idx] = ts.clone();
                        }
                    }
                    let call_id = p["call_id"].as_str().unwrap_or_default();
                    let output = p["output"].as_str().unwrap_or_default();
                    if let Some(sid) = codex_running_session_id(output) {
                        self.cmds.defer(call_id, sid);
                    } else if let Some(call) = self.cmds.complete(call_id) {
                        match call {
                            PendingCodexCall::Shell(shell) => {
                                complete_shell(&mut self.turns, &mut self.prs, &shell, output, &ts);
                            }
                            PendingCodexCall::SessionStdin { sid } => {
                                let finished = output.contains("Process exited with code ");
                                let bg = if finished {
                                    self.cmds.complete_deferred(&sid)
                                } else {
                                    self.cmds.peek_deferred(&sid).cloned()
                                };
                                if let Some(PendingCodexCall::Shell(shell)) = bg {
                                    complete_shell(
                                        &mut self.turns,
                                        &mut self.prs,
                                        &shell,
                                        output,
                                        &ts,
                                    );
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

    fn snapshot(&self) -> Activity {
        let mut turns = self.turns.clone();
        for (turn, end) in turns.iter_mut().zip(self.last_at.iter()) {
            turn.secs = super::secs_between(&turn.at, end).unwrap_or(0);
        }
        let mut usage = self.usage;
        let models =
            if !self.latest_model.is_empty() && (usage.input_total() > 0 || usage.output > 0) {
                let est = super::pricing::estimate_usd(
                    &self.latest_model,
                    usage.input,
                    usage.cache_read,
                    usage.output,
                );
                if usage.cost_usd == 0.0 {
                    usage.cost_usd = est;
                }
                vec![ModelUsage {
                    name: self.latest_model.clone(),
                    cost_usd: est,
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
            context: self.latest_context,
            model: self.latest_model.clone(),
            permission_mode: self.permission_mode.clone(),
            prs: self.prs.clone(),
            ..Activity::default()
        }
    }
}

/// Incremental Codex rollout activity scanner.
///
/// Tracks both `event_msg/user_message` and `response_item/message` user modes until the first
/// `event_msg/user_message` arrives, at which point the fallback scanner is dropped so memory
/// stays O(turns) rather than O(file size).
#[derive(Clone)]
pub(crate) struct CodexActivityScanner {
    event_core: CodexCore,
    fallback_core: Option<CodexCore>,
    seen_event_user: bool,
}

impl Default for CodexActivityScanner {
    fn default() -> Self {
        Self {
            event_core: CodexCore::new(true),
            fallback_core: Some(CodexCore::new(false)),
            seen_event_user: false,
        }
    }
}

impl CodexActivityScanner {
    pub(super) fn feed_lines(&mut self, data: &str) {
        for line in data.lines() {
            if !self.seen_event_user
                && line.contains("\"event_msg\"")
                && line.contains("\"user_message\"")
            {
                self.seen_event_user = true;
                self.fallback_core = None;
            }
            self.event_core.feed_line(line);
            if let Some(fb) = self.fallback_core.as_mut() {
                fb.feed_line(line);
            }
        }
    }

    pub(super) fn snapshot(&self) -> Activity {
        if self.seen_event_user {
            self.event_core.snapshot()
        } else {
            self.fallback_core
                .as_ref()
                .map_or_else(|| self.event_core.snapshot(), CodexCore::snapshot)
        }
    }
}

impl super::ActivityScanner for CodexActivityScanner {
    fn feed_lines(&mut self, data: &str) {
        CodexActivityScanner::feed_lines(self, data);
    }

    fn snapshot(&self) -> Activity {
        CodexActivityScanner::snapshot(self)
    }

    fn box_clone(&self) -> Box<dyn super::ActivityScanner> {
        Box::new(self.clone())
    }
}

/// Parses an OpenAI Codex rollout JSONL transcript into the shared [`Activity`] feed.
pub fn read(data: &str) -> Activity {
    let mut scanner = CodexActivityScanner::default();
    scanner.feed_lines(data);
    scanner.snapshot()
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

    #[test]
    fn codex_activity_stream_matches_full_read_across_cuts() {
        let lines_event = [
            json!({"timestamp": "2026-12-01T10:00:00Z", "type": "session_meta", "payload": {"id": "s", "cwd": "/r"}}),
            json!({"timestamp": "2026-12-01T10:00:01Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Dup user"}]}}),
            json!({"timestamp": "2026-12-01T10:00:02Z", "type": "event_msg", "payload": {"type": "user_message", "message": "Real user"}}),
            json!({"timestamp": "2026-12-01T10:00:03Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}}),
        ];
        let lines_fallback = [
            json!({"timestamp": "2026-12-01T10:00:00Z", "type": "session_meta", "payload": {"id": "s", "cwd": "/r"}}),
            json!({"timestamp": "2026-12-01T10:00:01Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Fallback user"}]}}),
            json!({"timestamp": "2026-12-01T10:00:03Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Answer."}]}}),
        ];
        let dir = std::env::temp_dir().join(format!("pa-codex-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (tag, lines) in [
            ("event", &lines_event[..]),
            ("fallback", &lines_fallback[..]),
        ] {
            let full: String = lines.iter().map(|v| format!("{v}\n")).collect();
            let want = read(&full);
            let path = dir.join(format!("{tag}.jsonl"));
            let mut stream = crate::activity::ActivityStream::for_kind(AgentKind::Codex);
            let mut last = None;
            for cut in [17, 63, 140, full.len()] {
                let end = cut.min(full.len());
                std::fs::write(&path, &full[..end]).unwrap();
                last = stream.update_file(&path);
            }
            assert_eq!(last.unwrap(), want, "case {tag}");
        }
        let mut empty = crate::activity::ActivityStream::for_kind(AgentKind::Opencode);
        let p = dir.join("event.jsonl");
        assert_eq!(empty.update_file(&p).unwrap(), Activity::default());
        let mut generic = crate::activity::ActivityStream::for_kind(AgentKind::Generic);
        assert_eq!(generic.update_file(&p).unwrap(), Activity::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
