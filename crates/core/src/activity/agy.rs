//! Activity parser for Antigravity CLI (`agy`) transcripts
//! (`~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`).

use super::{Activity, ModelUsage, Origin, Step, Subagent, Turn, Usage};
use crate::backend::ActivityInputs;
use crate::command_tracker::CommandTracker;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const CLIP: usize = 140;

fn clip(s: &str) -> String {
    let line = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() <= CLIP {
        line.to_string()
    } else {
        let mut out: String = line.chars().take(CLIP - 1).collect();
        out.push('…');
        out
    }
}

/// Counts trailing ASCII backslash bytes in `s`.
fn trailing_backslashes(s: &str) -> usize {
    s.bytes().rev().take_while(|&b| b == b'\\').count()
}

/// Decodes a JSON string argument that `agy` truncated in compact `transcript.jsonl`
/// by cutting the encoded string and appending `\n<truncated N bytes>` without a closing `"`.
fn decode_truncated_json_string(s: &str) -> Option<String> {
    let without_tail = s.strip_suffix(" bytes>")?;
    let (prefix, count) = without_tail.rsplit_once("\n<truncated ")?;
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut body = prefix.strip_prefix('"')?;
    // Drop a lone trailing backslash so it cannot escape the closing quote we add.
    if trailing_backslashes(body) % 2 == 1 {
        body = &body[..body.len() - 1];
    }
    // Drop an incomplete `\u` escape (`\u`, `\uH`, `\uHH`, `\uHHH`) at the cut boundary.
    let mut search_start = body.len().saturating_sub(5);
    while !body.is_char_boundary(search_start) {
        search_start += 1;
    }
    if let Some(rel) = body[search_start..].rfind("\\u") {
        let idx = search_start + rel;
        let hex = &body[idx + 2..];
        if hex.len() < 4
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && trailing_backslashes(&body[..idx]).is_multiple_of(2)
        {
            body = &body[..idx];
        }
    }
    // Drop a lone UTF-16 high surrogate `\uXXXX` whose matching low surrogate was cut off.
    if body.len() >= 6 {
        let idx = body.len() - 6;
        if body.is_char_boundary(idx)
            && body[idx..].starts_with("\\u")
            && trailing_backslashes(&body[..idx]).is_multiple_of(2)
        {
            if let Ok(code) = u16::from_str_radix(&body[idx + 2..], 16) {
                if (0xD800..=0xDBFF).contains(&code) {
                    body = &body[..idx];
                }
            }
        }
    }
    let closed = format!("\"{body}\"");
    serde_json::from_str::<String>(&closed).ok()
}

/// Agy serializes tool call argument values as JSON strings inside the `args` object
/// (e.g. `"Path": "\"/Users/mike/foo.rs\""`). Strip that inner JSON string layer,
/// recovering values truncated in compact transcripts.
pub(crate) fn unquote_arg(v: &Value) -> String {
    match v.as_str() {
        Some(s) => serde_json::from_str::<String>(s)
            .ok()
            .or_else(|| decode_truncated_json_string(s))
            .unwrap_or_else(|| s.to_string()),
        None => String::new(),
    }
}

pub(crate) fn extract_user_request(content: &str) -> &str {
    if let Some(start) = content.find("<USER_REQUEST>") {
        let after = &content[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim();
        }
        return after.trim();
    }
    content.trim()
}

pub(crate) fn parse_bg_task_id(content: &str) -> Option<&str> {
    const PREFIX: &str = "Tool is running as a background task with task id: ";
    content.lines().find_map(|line| {
        let (_, rest) = line.split_once(PREFIX)?;
        rest.split_whitespace().next().filter(|id| !id.is_empty())
    })
}

pub(crate) fn parse_bg_task_results(content: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = content;
    loop {
        let block = if let Some(after) = rest.strip_prefix("[Message] ") {
            after
        } else if let Some(idx) = rest.find("\n[Message] ") {
            &rest[idx + "\n[Message] ".len()..]
        } else {
            break;
        };
        let next = block.find("\n[Message] ");
        let (chunk, next_rest) = match next {
            Some(idx) => (&block[..idx], &block[idx..]),
            None => (block, ""),
        };
        if let Some((header, body)) = chunk.split_once('\n') {
            if let Some((_, after_id)) = header.split_once("content=Task id \"") {
                if let Some((task_id, tail)) = after_id.split_once('"') {
                    if tail.starts_with(" finished with result:") && !task_id.is_empty() {
                        let body = body.trim_end();
                        let body = body
                            .strip_suffix("</SYSTEM_MESSAGE>")
                            .unwrap_or(body)
                            .trim_end();
                        out.push((task_id, body));
                    }
                }
            }
        }
        rest = next_rest;
    }
    out
}

pub(crate) fn parse_exit_code(content: &str) -> Option<i32> {
    for line in content.lines() {
        if let Some(rest) = line.trim().strip_prefix("Command exited with code ") {
            if let Ok(code) = rest.trim_end_matches('.').parse::<i32>() {
                return Some(code);
            }
        }
    }
    None
}

fn first_question_text(args: &Value) -> String {
    let raw = unquote_arg(&args["questions"]);
    if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&raw) {
        if let Some(q) = arr.first().and_then(|v| v["question"].as_str()) {
            return clip(q);
        }
    }
    String::new()
}

fn count_lines(s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        s.lines().count()
    }
}

fn push_explore(steps: &mut Vec<Step>, path: String) {
    if let Some(Step::Explore { calls, files }) = steps.last_mut() {
        *calls += 1;
        if !path.is_empty() && !files.contains(&path) && files.len() < 8 {
            files.push(path);
        }
        return;
    }
    let files = if path.is_empty() {
        Vec::new()
    } else {
        vec![path]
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

#[derive(Clone)]
struct PendingCmd {
    turn_idx: usize,
    step_idx: usize,
    started: String,
    cmd: String,
}

/// Fast substring pre-filter before calling `serde_json::from_str` on `agy` transcript lines.
fn agy_line_relevant(line: &str) -> bool {
    line.contains("USER_INPUT")
        || line.contains("PLANNER_RESPONSE")
        || line.contains("GENERIC")
        || line.contains("SYSTEM_MESSAGE")
}

/// Incremental line-by-line parser for Antigravity CLI (`agy`) JSONL transcripts.
#[derive(Clone, Default)]
pub struct AgyActivityScanner {
    turns: Vec<Turn>,
    last_at: Vec<String>,
    usage: Usage,
    by_model: HashMap<String, (u64, u64, u64)>,
    latest_model: String,
    latest_context: u64,
    // Pending tool steps waiting for their corresponding `GENERIC` or `SYSTEM_MESSAGE` result.
    cmds: CommandTracker<PendingCmd>,
    pending_asks: Vec<(usize, usize)>,
}

impl AgyActivityScanner {
    pub fn feed_lines(&mut self, data: &str) {
        let Self {
            turns,
            last_at,
            usage,
            by_model,
            latest_model,
            latest_context,
            cmds,
            pending_asks,
        } = self;

        for line in data.lines() {
            if !agy_line_relevant(line) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let at = v["created_at"].as_str().unwrap_or_default().to_string();
            match v["type"].as_str() {
                Some("USER_INPUT") => {
                    let raw = v["content"].as_str().unwrap_or_default();
                    let req = extract_user_request(raw);
                    if req.is_empty() {
                        continue;
                    }
                    let from = if req.starts_with('/') {
                        Origin::Command
                    } else {
                        Origin::Person
                    };
                    turns.push(Turn {
                        from,
                        text: clip(req),
                        at: at.clone(),
                        steps: Vec::new(),
                        answer: None,
                        secs: 0,
                        input: 0,
                        output: 0,
                    });
                    last_at.push(at);
                }
                Some("PLANNER_RESPONSE") => {
                    let uncached = v["input_tokens"].as_u64().unwrap_or(0);
                    let cache_read = v["cache_read_tokens"].as_u64().unwrap_or(0);
                    let input = uncached + cache_read;
                    let output = v["output_tokens"].as_u64().unwrap_or(0);
                    let model = v["model"].as_str().unwrap_or_default();
                    if input > 0 || output > 0 {
                        usage.input += uncached;
                        usage.cache_read += cache_read;
                        usage.output += output;
                        *latest_context = input;
                        if !model.is_empty() {
                            *latest_model = model.to_string();
                            let entry = by_model.entry(model.to_string()).or_default();
                            entry.0 += uncached;
                            entry.1 += cache_read;
                            entry.2 += output;
                        }
                    }
                    let Some(turn_idx) = turns.len().checked_sub(1) else {
                        continue;
                    };
                    let turn = &mut turns[turn_idx];
                    turn.input += input;
                    turn.output += output;
                    if !at.is_empty() {
                        last_at[turn_idx] = at.clone();
                    }

                    let calls = v["tool_calls"].as_array();
                    if let Some(calls) = calls {
                        for tc in calls {
                            let name = tc["name"].as_str().unwrap_or_default();
                            let args = &tc["args"];
                            match name {
                                "read_file" | "view_file" | "find_by_name" | "grep_search"
                                | "list_dir" => {
                                    let p = unquote_arg(&args["Path"]);
                                    let p = if p.is_empty() {
                                        unquote_arg(&args["SearchPath"])
                                    } else {
                                        p
                                    };
                                    push_explore(&mut turn.steps, p);
                                }
                                "edit_file" => {
                                    let file = unquote_arg(&args["Path"]);
                                    let added = count_lines(&unquote_arg(&args["Replacement"]));
                                    let removed = count_lines(&unquote_arg(&args["Target"]));
                                    if !file.is_empty() {
                                        push_edit(&mut turn.steps, file, added, removed, false);
                                    }
                                }
                                "write_file" => {
                                    let file = unquote_arg(&args["Path"]);
                                    let added = count_lines(&unquote_arg(&args["Content"]));
                                    if !file.is_empty() {
                                        push_edit(&mut turn.steps, file, added, 0, true);
                                    }
                                }
                                "run_command" => {
                                    let cmd = unquote_arg(&args["CommandLine"]);
                                    let text = if cmd.is_empty() {
                                        clip(&unquote_arg(&args["toolSummary"]))
                                    } else {
                                        clip(&cmd)
                                    };
                                    let step_idx = turn.steps.len();
                                    turn.steps.push(Step::Command {
                                        text,
                                        secs: None,
                                        failed: false,
                                    });
                                    cmds.push_fifo(PendingCmd {
                                        turn_idx,
                                        step_idx,
                                        started: at.clone(),
                                        cmd,
                                    });
                                }
                                "ask_question" => {
                                    let q = first_question_text(args);
                                    let step_idx = turn.steps.len();
                                    turn.steps.push(Step::Ask {
                                        question: q,
                                        answer: None,
                                        secs: None,
                                    });
                                    pending_asks.push((turn_idx, step_idx));
                                }
                                "invoke_subagent" => {
                                    let role = unquote_arg(&args["Role"]);
                                    let text = if role.is_empty() {
                                        clip(&unquote_arg(&args["Prompt"]))
                                    } else {
                                        clip(&role)
                                    };
                                    turn.steps.push(Step::Agent { text });
                                }
                                "search_web" | "read_url_content" => {
                                    let url = unquote_arg(&args["url"]);
                                    let url = if url.is_empty() {
                                        unquote_arg(&args["query"])
                                    } else {
                                        url
                                    };
                                    if !url.is_empty() {
                                        turn.steps.push(Step::Fetch { url: clip(&url) });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Some(content) = v["content"].as_str() {
                        let trimmed = content.trim();
                        if !trimmed.is_empty() && calls.is_none_or(Vec::is_empty) {
                            turn.answer = Some(clip(trimmed));
                        }
                    }
                }
                Some("GENERIC") => {
                    let Some(turn_idx) = turns.len().checked_sub(1) else {
                        continue;
                    };
                    if !at.is_empty() {
                        last_at[turn_idx] = at.clone();
                    }
                    let content = v["content"].as_str().unwrap_or_default();
                    if let Some(code) = parse_exit_code(content) {
                        if let Some(p) = cmds.complete_fifo() {
                            if let Some(Step::Command { secs, failed, .. }) = turns
                                .get_mut(p.turn_idx)
                                .and_then(|t| t.steps.get_mut(p.step_idx))
                            {
                                *failed = code != 0;
                                *secs =
                                    match (crate::time::secs(&p.started), crate::time::secs(&at)) {
                                        (Some(a), Some(b)) if b >= a => Some((b - a) as u64),
                                        _ => Some(0),
                                    };
                            }
                            if code == 0 {
                                if let Some((number, url, action)) =
                                    crate::extract::pr_step_from_shell(&p.cmd, content)
                                {
                                    if let Some(turn) = turns.get_mut(p.turn_idx) {
                                        turn.steps.push(Step::Pr {
                                            number,
                                            url,
                                            action,
                                        });
                                    }
                                }
                            }
                        }
                    } else if content.contains("Tool is running as a background task") {
                        if let Some(id) = parse_bg_task_id(content) {
                            cmds.defer_fifo(id);
                        } else {
                            cmds.drop_fifo();
                        }
                    } else if content.contains("Encountered error in tool execution") {
                        cmds.drop_fifo();
                    } else if content.contains("\nA1: ") || content.starts_with("A1: ") {
                        if let Some((ti, si)) = pending_asks.first().copied() {
                            pending_asks.remove(0);
                            if let Some(Step::Ask { answer, .. }) =
                                turns.get_mut(ti).and_then(|t| t.steps.get_mut(si))
                            {
                                let a1 = content
                                    .lines()
                                    .find_map(|l| l.strip_prefix("A1: "))
                                    .unwrap_or_default();
                                if !a1.is_empty() {
                                    *answer = Some(clip(a1));
                                }
                            }
                        }
                    }
                }
                Some("SYSTEM_MESSAGE") => {
                    let content = v["content"].as_str().unwrap_or_default();
                    for (task_id, body) in parse_bg_task_results(content) {
                        let Some(code) = parse_exit_code(body) else {
                            continue;
                        };
                        let Some(p) = cmds.complete_deferred(task_id) else {
                            continue;
                        };
                        if !at.is_empty() {
                            if let Some(slot) = last_at.get_mut(p.turn_idx) {
                                *slot = at.clone();
                            }
                        }
                        if let Some(Step::Command { secs, failed, .. }) = turns
                            .get_mut(p.turn_idx)
                            .and_then(|t| t.steps.get_mut(p.step_idx))
                        {
                            *failed = code != 0;
                            *secs = match (crate::time::secs(&p.started), crate::time::secs(&at)) {
                                (Some(a), Some(b)) if b >= a => Some((b - a) as u64),
                                _ => Some(0),
                            };
                        }
                        if code == 0 {
                            if let Some((number, url, action)) =
                                crate::extract::pr_step_from_shell(&p.cmd, body)
                            {
                                if let Some(turn) = turns.get_mut(p.turn_idx) {
                                    turn.steps.push(Step::Pr {
                                        number,
                                        url,
                                        action,
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn snapshot(&self) -> Activity {
        let mut turns = self.turns.clone();
        for (t, end) in turns.iter_mut().zip(&self.last_at) {
            if let (Some(a), Some(b)) = (crate::time::secs(&t.at), crate::time::secs(end)) {
                if b >= a {
                    t.secs = (b - a) as u64;
                }
            }
        }
        let mut models: Vec<ModelUsage> = self
            .by_model
            .iter()
            .map(|(name, (uncached, cache_read, output))| ModelUsage {
                name: name.clone(),
                cost_usd: super::pricing::estimate_usd(name, *uncached, *cache_read, *output),
                input: *uncached + *cache_read,
                output: *output,
            })
            .collect();
        models.sort_by_key(|a| std::cmp::Reverse(a.input + a.output));
        let mut usage = self.usage;
        if usage.cost_usd == 0.0 {
            usage.cost_usd = models.iter().map(|m| m.cost_usd).sum();
        }
        Activity {
            turns,
            usage,
            models,
            context: self.latest_context,
            model: self.latest_model.clone(),
            ..Default::default()
        }
    }

    pub fn finish(mut self) -> Activity {
        for (t, end) in self.turns.iter_mut().zip(&self.last_at) {
            if let (Some(a), Some(b)) = (crate::time::secs(&t.at), crate::time::secs(end)) {
                if b >= a {
                    t.secs = (b - a) as u64;
                }
            }
        }
        let mut models: Vec<ModelUsage> = self
            .by_model
            .into_iter()
            .map(|(name, (uncached, cache_read, output))| ModelUsage {
                cost_usd: super::pricing::estimate_usd(&name, uncached, cache_read, output),
                name,
                input: uncached + cache_read,
                output,
            })
            .collect();
        models.sort_by_key(|a| std::cmp::Reverse(a.input + a.output));
        let mut usage = self.usage;
        if usage.cost_usd == 0.0 {
            usage.cost_usd = models.iter().map(|m| m.cost_usd).sum();
        }
        Activity {
            turns: std::mem::take(&mut self.turns),
            usage,
            models,
            context: self.latest_context,
            model: self.latest_model,
            ..Default::default()
        }
    }
}

impl super::ActivityScanner for AgyActivityScanner {
    fn feed_lines(&mut self, data: &str) {
        AgyActivityScanner::feed_lines(self, data);
    }

    fn snapshot(&self) -> Activity {
        AgyActivityScanner::snapshot(self)
    }

    fn box_clone(&self) -> Box<dyn super::ActivityScanner> {
        Box::new(self.clone())
    }
}

/// Parses an `agy` `transcript.jsonl` into the shared [`Activity`] feed.
pub fn read(data: &str) -> Activity {
    let mut scanner = AgyActivityScanner::default();
    scanner.feed_lines(data);
    scanner.finish()
}

/// `<data_dir>` and the subagents of the `agy` session whose transcript is at
/// `<data_dir>/brain/<parent_id>/.system_generated/logs/transcript.jsonl`.
fn children_of(transcript_path: &Path) -> Option<(&Path, Vec<crate::detect::AgySubagent>)> {
    let parent_dir = transcript_path
        .parent() // logs
        .and_then(Path::parent) // .system_generated
        .and_then(Path::parent)?;
    let parent_id = parent_dir.file_name()?.to_str()?;
    let data_dir = parent_dir.parent()?.parent()?;
    let db = data_dir.join("conversation_summaries.db");
    let children = crate::detect::agy_subagents(&db.to_string_lossy(), parent_id);
    Some((data_dir, children))
}

fn child_transcript(data_dir: &Path, id: &str) -> PathBuf {
    data_dir
        .join("brain")
        .join(id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

/// Paths of subagent `transcript.jsonl` files for an `agy` parent transcript, so caches
/// invalidate when a subagent spawns or writes.
pub(crate) fn subagent_transcript_paths(transcript_path: &Path) -> Vec<PathBuf> {
    let Some((data_dir, children)) = children_of(transcript_path) else {
        return Vec::new();
    };
    children
        .iter()
        .map(|c| child_transcript(data_dir, &c.id))
        .collect()
}

/// The transcripts, plus the subagents' state: it changes in the database with no transcript
/// write. The database file itself is no input: every `agy` session writes it.
pub(crate) fn activity_inputs(transcript_path: &Path) -> ActivityInputs {
    let mut inputs = ActivityInputs {
        files: vec![transcript_path.to_path_buf()],
        ..Default::default()
    };
    if let Some((data_dir, children)) = children_of(transcript_path) {
        for c in children {
            inputs.files.push(child_transcript(data_dir, &c.id));
            inputs.subagents.push((c.title, c.running));
        }
    }
    inputs
}

/// Child (subagent) runs of an `agy` session whose transcript is at
/// `<data_dir>/brain/<parent_id>/.system_generated/logs/transcript.jsonl`.
pub fn subagents(transcript_path: &Path) -> Vec<Subagent> {
    let Some((data_dir, children)) = children_of(transcript_path) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(children.len());
    for child in children {
        let child_tr = child_transcript(data_dir, &child.id);
        let kind = match (child.is_swarm, child.agent_name.is_empty()) {
            (true, false) => format!("swarm · {}", child.agent_name),
            (true, true) => "swarm".into(),
            (false, false) => child.agent_name.clone(),
            (false, true) => "subagent".into(),
        };
        let mut sub = Subagent {
            text: clip(&child.title),
            kind,
            finished: !child.running,
            ..Default::default()
        };
        if let Ok(data) = std::fs::read_to_string(&child_tr) {
            let a = read(&data);
            let mut files: Vec<&str> = Vec::new();
            if let Some(first) = a.turns.first() {
                sub.at = first.at.clone();
                if sub.text.is_empty() {
                    sub.text = first.text.clone();
                }
            }
            for t in &a.turns {
                sub.secs += t.secs;
                sub.output += t.output;
                for st in &t.steps {
                    match st {
                        Step::Command { failed, .. } => {
                            sub.commands += 1;
                            sub.failed += usize::from(*failed);
                        }
                        Step::Edit {
                            file,
                            added,
                            removed,
                            ..
                        } => {
                            if !files.contains(&file.as_str()) {
                                files.push(file);
                            }
                            sub.added += added;
                            sub.removed += removed;
                        }
                        _ => {}
                    }
                }
            }
            sub.files = files.len();
        }
        if !sub.text.is_empty() || !sub.at.is_empty() {
            out.push(sub);
        }
    }
    out.sort_by(|a, b| a.at.cmp(&b.at));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_transcript_turns_tools_and_tokens() {
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:18:55Z","content":"<USER_REQUEST>\nFix the tests\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:18:56Z","model":"gemini-4-neon-medium","input_tokens":1000,"cache_read_tokens":500,"output_tokens":200,"tool_calls":[{"name":"read_file","args":{"Path":"\"/w/src/lib.rs\""}},{"name":"grep_search","args":{"SearchPath":"\"/w/src\""}},{"name":"edit_file","args":{"Path":"\"/w/src/lib.rs\"","Target":"\"old\"","Replacement":"\"new1\nnew2\""}},{"name":"run_command","args":{"CommandLine":"\"cargo test\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:19:01Z","content":"Command exited with code 1.\nerror"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:19:05Z","model":"gemini-4-neon-medium","input_tokens":2000,"cache_read_tokens":0,"output_tokens":100,"content":"All done.\nDetails below."}"#,
        ]
        .join("\n");

        let feed = read(&data);
        assert_eq!(feed.turns.len(), 1);
        assert_eq!(feed.model, "gemini-4-neon-medium");
        assert_eq!(feed.usage.input, 3000);
        assert_eq!(feed.usage.cache_read, 500);
        assert_eq!(feed.usage.output, 300);
        assert_eq!(feed.context, 2000);

        let t = &feed.turns[0];
        assert_eq!(t.from, Origin::Person);
        assert_eq!(t.text, "Fix the tests");
        assert_eq!(t.secs, 10);
        assert_eq!(t.answer.as_deref(), Some("All done."));
        assert_eq!(t.steps.len(), 3);
        assert_eq!(
            t.steps[0],
            Step::Explore {
                calls: 2,
                files: vec!["/w/src/lib.rs".into(), "/w/src".into()]
            }
        );
        assert_eq!(
            t.steps[1],
            Step::Edit {
                file: "/w/src/lib.rs".into(),
                added: 2,
                removed: 1,
                created: false
            }
        );
        assert_eq!(
            t.steps[2],
            Step::Command {
                text: "cargo test".into(),
                secs: Some(5),
                failed: true
            }
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn lists_agy_subagents_from_conversation_summaries_and_transcript() {
        let root = std::env::temp_dir().join(format!("pa-agy-sub-act-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let parent_tr = root.join("brain/parent-1/.system_generated/logs/transcript.jsonl");
        let child_tr = root.join("brain/child-1/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(parent_tr.parent().unwrap()).unwrap();
        std::fs::create_dir_all(child_tr.parent().unwrap()).unwrap();
        std::fs::write(&parent_tr, b"").unwrap();
        std::fs::write(
            &child_tr,
            concat!(
                r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nInspect parser\n</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:04Z","model":"gemini-4-neon","input_tokens":500,"output_tokens":50,"content":"Looks good"}"#,
                "\n"
            ),
        )
        .unwrap();

        let db = root.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                last_modified_time TEXT,
                workspace_uris TEXT,
                status TEXT,
                parent_conversation_id TEXT,
                nesting_depth INTEGER,
                killed INTEGER
            );
            INSERT INTO conversation_summaries VALUES (
                'child-1', 'Codebase Researcher', '', '2026-11-29 05:00:04+00:00',
                '[]', 'CASCADE_RUN_STATUS_IDLE', 'parent-1', 1, 0
            );",
        )
        .unwrap();

        let subs = subagents(&parent_tr);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].text, "Codebase Researcher");
        assert_eq!(subs[0].kind, "subagent");
        assert_eq!(subs[0].at, "2026-11-29T05:00:00Z");
        assert_eq!(subs[0].secs, 4);
        assert_eq!(subs[0].output, 50);
        assert!(subs[0].finished);
        assert_eq!(subagent_transcript_paths(&parent_tr), vec![child_tr]);

        // Current schema: idle, but waiting for its own subagents, is not finished.
        conn.execute_batch(
            "ALTER TABLE conversation_summaries ADD COLUMN agent_name TEXT NOT NULL DEFAULT '';
             ALTER TABLE conversation_summaries ADD COLUMN group_id TEXT NOT NULL DEFAULT '';
             ALTER TABLE conversation_summaries ADD COLUMN not_fully_idle NUMERIC NOT NULL DEFAULT 1;",
        )
        .unwrap();
        drop(conn);
        let subs = subagents(&parent_tr);
        assert_eq!(subs.len(), 1);
        assert!(!subs[0].finished);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_command_does_not_shift_queue_and_gh_pr_emits_step() {
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nship\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo test\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Tool is running as a background task with task id: t1"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:03Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"gh pr create --title x\""}}]}"#,
            r#"{"step_index":4,"type":"GENERIC","created_at":"2026-11-29T05:00:05Z","content":"Command exited with code 0.\nhttps://github.com/acme/app/pull/77\n"}"#,
        ]
        .join("\n");
        let feed = read(&data);
        let steps = &feed.turns[0].steps;
        assert_eq!(
            steps[0],
            Step::Command {
                text: "cargo test".into(),
                secs: None,
                failed: false,
            }
        );
        assert_eq!(
            steps[1],
            Step::Command {
                text: "gh pr create --title x".into(),
                secs: Some(2),
                failed: false,
            }
        );
        assert_eq!(
            steps[2],
            Step::Pr {
                number: 77,
                url: "https://github.com/acme/app/pull/77".into(),
                action: "created".into(),
            }
        );
    }

    #[test]
    fn background_command_finishing_in_system_message_updates_step_and_emits_pr() {
        let sys_content = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-11-29T05:00:12Z sender=conv/task-358 priority=MESSAGE_PRIORITY_HIGH content=Task id \"conv/task-358\" finished with result:\n",
            "Duration: 10s\n",
            "Command exited with code 0.\n\n",
            "Command output:\n",
            "remote: Create a pull request for 'feat' on GitHub by visiting:\n",
            "remote:      https://github.com/acme/app/pull/new/feat\n",
            "To github.com:acme/app.git\n",
            " * [new branch]      feat -> feat\n",
            "\r\u{28fe}\rhttps://github.com/acme/app/pull/731\r\n",
            "\nLog: file:///tmp/task-358.log\n",
            "</SYSTEM_MESSAGE>",
        );
        let sys_line = serde_json::json!({
            "step_index": 3,
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-11-29T05:00:12Z",
            "content": sys_content,
        })
        .to_string();
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nopen stacked pr\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"git push -u origin feat && gh pr create --title x\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Tool is running as a background task with task id: conv/task-358"}"#,
            &sys_line,
        ]
        .join("\n");

        let feed = read(&data);
        let steps = &feed.turns[0].steps;
        assert_eq!(
            steps[0],
            Step::Command {
                text: "git push -u origin feat && gh pr create --title x".into(),
                secs: Some(11),
                failed: false,
            }
        );
        assert_eq!(
            steps[1],
            Step::Pr {
                number: 731,
                url: "https://github.com/acme/app/pull/731".into(),
                action: "created".into(),
            }
        );
    }

    #[test]
    fn agy_activity_stream_matches_full_read_across_cuts() {
        let dir = std::env::temp_dir().join(format!("pa-agy-act-inc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("transcript.jsonl");
        let full = concat!(
            r#"{"type":"USER_INPUT","created_at":"2026-12-01T10:00:00Z","content":"<USER_REQUEST>\nShip it\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","created_at":"2026-12-01T10:00:02Z","model":"gemini-4-neon","input_tokens":100,"cache_read_tokens":50,"output_tokens":20,"tool_calls":[{"name":"run_command","args":{"CommandLine":"\"gh pr view 42\""}}]}"#,
            "\n",
            r#"{"type":"GENERIC","created_at":"2026-12-01T10:00:05Z","content":"Command exited with code 0.\n\nCommand output:\nhttps://github.com/acme/app/pull/42"}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","created_at":"2026-12-01T10:00:07Z","model":"gemini-4-neon","input_tokens":120,"output_tokens":10,"content":"Done!"}"#,
            "\n",
        );
        let bytes = full.as_bytes();
        let mut stream = crate::activity::ActivityStream::for_kind(crate::agent::AgentKind::Agy);
        for cut in [25, 110, 240, 390, bytes.len() - 4, bytes.len()] {
            std::fs::write(&file, &bytes[..cut]).unwrap();
            let got = stream.update_file(&file).unwrap();
            let expected = read(&String::from_utf8_lossy(&bytes[..cut]));
            assert_eq!(got, expected, "mismatch at cut {cut}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unquote_arg_decodes_truncated_json_strings() {
        // Normal JSON-encoded string
        assert_eq!(
            unquote_arg(&serde_json::json!("\"hello\\nworld\"")),
            "hello\nworld"
        );

        // Truncated multiline CommandLine ending in `\n<truncated 1261 bytes>`
        let trunc_cmd = "\"cd /repo\\nset -e\\ngit push -u origin feat\\ngh pr create \\\\\\n  --title \\\"t\\\" \\\\\\n  --body \\\"$(cat <<'EOF'\\nbody\n<truncated 1261 bytes>";
        assert_eq!(
            unquote_arg(&serde_json::json!(trunc_cmd)),
            "cd /repo\nset -e\ngit push -u origin feat\ngh pr create \\\n  --title \"t\" \\\n  --body \"$(cat <<'EOF'\nbody"
        );

        // Odd trailing backslash is stripped so it does not escape the added quote
        assert_eq!(
            unquote_arg(&serde_json::json!("\"\\\"foo\\\",\\\n<truncated 10 bytes>")),
            "\"foo\","
        );

        // Even trailing backslashes represent a literal backslash and are preserved
        assert_eq!(
            unquote_arg(&serde_json::json!("\"path\\\\\n<truncated 10 bytes>")),
            "path\\"
        );

        // Incomplete \u escape is stripped
        assert_eq!(
            unquote_arg(&serde_json::json!("\"abc\\u20\n<truncated 10 bytes>")),
            "abc"
        );

        // Escaped \\u20 is literal text and is preserved
        assert_eq!(
            unquote_arg(&serde_json::json!("\"abc\\\\u20\n<truncated 10 bytes>")),
            "abc\\u20"
        );

        // Lone UTF-16 high surrogate is stripped
        assert_eq!(
            unquote_arg(&serde_json::json!("\"ok\\uD83D\n<truncated 10 bytes>")),
            "ok"
        );

        // Cut surrogate pair (\uD83D\uDE) strips both incomplete low and orphaned high surrogate
        assert_eq!(
            unquote_arg(&serde_json::json!("\"ok\\uD83D\\uDE\n<truncated 10 bytes>")),
            "ok"
        );

        // Multibyte UTF-8 right before the cut boundary does not panic
        assert_eq!(
            unquote_arg(&serde_json::json!("\"привет\\u2\n<truncated 5 bytes>")),
            "привет"
        );

        // Non-truncated plain string starting with `"` is left untouched
        let plain = "\"not-json-string";
        assert_eq!(unquote_arg(&serde_json::json!(plain)), plain);
    }

    #[test]
    fn truncated_background_gh_pr_create_emits_clean_command_and_pr_step() {
        let cmd = "\"cd /repo\\ngit push -u origin design/rail-active\\ngh pr create --title \\\"feat\\\" --body \\\"$(cat <<'EOF'\\nbody\n<truncated 900 bytes>";
        let call_line = serde_json::json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-20T16:29:19Z",
            "tool_calls": [{
                "name": "run_command",
                "args": { "CommandLine": cmd }
            }]
        })
        .to_string();
        let sys_content = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-12-20T16:29:32Z sender=conv/task-175 priority=MESSAGE_PRIORITY_HIGH content=Task id \"conv/task-175\" finished with result:\n",
            "Duration: 13s\n",
            "Command exited with code 0.\n\n",
            "Command output:\n",
            "https://github.com/acme/app/pull/826\r\n",
            "\nLog: file:///tmp/task-175.log\n",
            "</SYSTEM_MESSAGE>",
        );
        let sys_line = serde_json::json!({
            "step_index": 3,
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-12-20T16:29:32Z",
            "content": sys_content,
        })
        .to_string();
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-20T16:29:00Z","content":"<USER_REQUEST>\nopen pr\n</USER_REQUEST>"}"#,
            &call_line,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-12-20T16:29:20Z","content":"Tool is running as a background task with task id: conv/task-175"}"#,
            &sys_line,
        ]
        .join("\n");

        let feed = read(&data);
        let steps = &feed.turns[0].steps;
        assert_eq!(
            steps[0],
            Step::Command {
                text: "cd /repo".into(),
                secs: Some(13),
                failed: false,
            }
        );
        assert_eq!(
            steps[1],
            Step::Pr {
                number: 826,
                url: "https://github.com/acme/app/pull/826".into(),
                action: "created".into(),
            }
        );
    }
}
