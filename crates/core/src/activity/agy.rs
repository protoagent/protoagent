//! Activity parser for Antigravity CLI (`agy`) transcripts
//! (`~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`).

use super::{Activity, ModelUsage, Origin, Step, Turn, Usage};
use serde_json::Value;
use std::collections::HashMap;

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

/// Agy serializes tool call argument values as JSON strings inside the `args` object
/// (e.g. `"Path": "\"/Users/mike/foo.rs\""`). Strip that inner JSON string layer.
pub(crate) fn unquote_arg(v: &Value) -> String {
    match v.as_str() {
        Some(s) => serde_json::from_str::<String>(s).unwrap_or_else(|_| s.to_string()),
        None => String::new(),
    }
}

fn extract_user_request(content: &str) -> &str {
    if let Some(start) = content.find("<USER_REQUEST>") {
        let after = &content[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim();
        }
        return after.trim();
    }
    content.trim()
}

fn parse_exit_code(content: &str) -> Option<i32> {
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

/// Parses an `agy` `transcript.jsonl` into the shared [`Activity`] feed.
pub fn read(data: &str) -> Activity {
    let mut turns: Vec<Turn> = Vec::new();
    let mut last_at: Vec<String> = Vec::new();
    let mut usage = Usage::default();
    let mut by_model: HashMap<String, (u64, u64)> = HashMap::new();
    let mut latest_model = String::new();
    let mut latest_context = 0u64;

    // Pending tool steps waiting for their corresponding `GENERIC` result step.
    let mut pending_cmds: Vec<(usize, usize, String)> = Vec::new();
    let mut pending_asks: Vec<(usize, usize)> = Vec::new();

    for line in data.lines() {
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
                let input = v["input_tokens"].as_u64().unwrap_or(0)
                    + v["cache_read_tokens"].as_u64().unwrap_or(0);
                let output = v["output_tokens"].as_u64().unwrap_or(0);
                let model = v["model"].as_str().unwrap_or_default();
                if input > 0 || output > 0 {
                    usage.input += input;
                    usage.output += output;
                    latest_context = input;
                    if !model.is_empty() {
                        latest_model = model.to_string();
                        let entry = by_model.entry(model.to_string()).or_default();
                        entry.0 += input;
                        entry.1 += output;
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
                                pending_cmds.push((turn_idx, step_idx, at.clone()));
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
                    if let Some((ti, si, started)) = pending_cmds.first().cloned() {
                        pending_cmds.remove(0);
                        if let Some(Step::Command { secs, failed, .. }) =
                            turns.get_mut(ti).and_then(|t| t.steps.get_mut(si))
                        {
                            *failed = code != 0;
                            *secs = match (crate::time::secs(&started), crate::time::secs(&at)) {
                                (Some(a), Some(b)) if b >= a => Some((b - a) as u64),
                                _ => Some(0),
                            };
                        }
                    }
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
            _ => {}
        }
    }

    for (t, end) in turns.iter_mut().zip(&last_at) {
        if let (Some(a), Some(b)) = (crate::time::secs(&t.at), crate::time::secs(end)) {
            if b >= a {
                t.secs = (b - a) as u64;
            }
        }
    }

    let mut models: Vec<ModelUsage> = by_model
        .into_iter()
        .map(|(name, (input, output))| ModelUsage {
            name,
            cost_usd: 0.0,
            input,
            output,
        })
        .collect();
    models.sort_by_key(|a| std::cmp::Reverse(a.input + a.output));

    Activity {
        turns,
        usage,
        models,
        context: latest_context,
        model: latest_model,
        ..Default::default()
    }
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
        assert_eq!(feed.usage.input, 3500);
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
}
