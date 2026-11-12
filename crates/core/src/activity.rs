//! Activity: a Claude Code transcript as turns of notable steps, for the inspector's feed.
//!
//! Reads the same `user` / `assistant` lines as `extract` (`message.content` blocks) plus the
//! `toolUseResult` Claude stores next to a tool result (`structuredPatch`, `gitOperation`).
//! Reading is folded into one step per run of reads: in real sessions most calls are `sed`,
//! `grep` and `cat`, and the feed is about what changed, failed, waited or shipped.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One prompt and what the agent did about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub from: Origin,
    /// the prompt's first line (`clip`); a notification's summary
    pub text: String,
    /// RFC 3339 of the prompt
    pub at: String,
    pub steps: Vec<Step>,
    /// the first line of the agent's last text with no tool call after it
    pub answer: Option<String>,
    /// prompt to the turn's last line
    pub secs: u64,
}

/// Who started a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Person,
    /// a slash command: `text` is `/name args`
    Command,
    /// a background task (subagent, workflow) finished and woke the agent
    Task,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    /// a run of read-only calls: Read, Grep, Glob and shell reads (`sed -n`, `grep`, `git log`)
    Explore {
        calls: usize,
        files: Vec<String>,
    },
    /// one file, consecutive edits summed
    Edit {
        file: String,
        added: usize,
        removed: usize,
        created: bool,
    },
    /// `secs` None: no result yet, still running
    Command {
        text: String,
        secs: Option<u64>,
        failed: bool,
    },
    /// a question to the person (AskUserQuestion); `answer` None while it waits
    Ask {
        question: String,
        answer: Option<String>,
        secs: Option<u64>,
    },
    Agent {
        text: String,
    },
    Pr {
        number: u64,
        url: String,
        action: String,
    },
}

/// Turns of a transcript's text, oldest first. Subagent lines (`isSidechain`) are left out.
pub fn turns(data: &str) -> Vec<Turn> {
    let mut out: Vec<Turn> = Vec::new();
    // tool_use id → (index in the current turn's steps, start)
    let mut open: std::collections::HashMap<String, (usize, String)> = Default::default();
    for line in data.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let role = v["type"].as_str().unwrap_or_default();
        if !matches!(role, "user" | "assistant") || v["isSidechain"] == true || v["isMeta"] == true
        {
            continue;
        }
        let ts = v["timestamp"].as_str().unwrap_or_default();
        if let Some((from, text)) = prompt(&v) {
            open.clear();
            out.push(Turn {
                from,
                text: clip(&text),
                at: ts.into(),
                steps: Vec::new(),
                answer: None,
                secs: 0,
            });
            continue;
        }
        let Some(turn) = out.last_mut() else {
            continue;
        };
        turn.secs = secs_between(&turn.at, ts).unwrap_or(turn.secs);
        let Some(blocks) = v["message"]["content"].as_array() else {
            continue;
        };
        for b in blocks {
            match b["type"].as_str() {
                Some("text") if role == "assistant" => {
                    turn.answer = b["text"].as_str().map(clip);
                }
                Some("tool_use") => {
                    turn.answer = None;
                    let id = b["id"].as_str().unwrap_or_default().to_string();
                    if let Some(i) = call(&mut turn.steps, b) {
                        open.insert(id, (i, ts.into()));
                    }
                }
                Some("tool_result") => {
                    let id = b["tool_use_id"].as_str().unwrap_or_default();
                    if let Some((i, start)) = open.remove(id) {
                        result(&mut turn.steps, i, b, &v["toolUseResult"], &start, ts);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// A person's prompt, a slash command or a task notification; None for tool results.
fn prompt(v: &Value) -> Option<(Origin, String)> {
    if v["type"] != "user" {
        return None;
    }
    let text = match &v["message"]["content"] {
        Value::String(s) => s.clone(),
        Value::Array(a) => {
            let texts: Vec<&str> = a
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect();
            if texts.is_empty() {
                return None;
            }
            texts.join("\n")
        }
        _ => return None,
    };
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let start = text.find(&open)? + open.len();
        let end = text[start..].find(&format!("</{name}>"))? + start;
        Some(text[start..end].trim().to_string())
    };
    if text.starts_with("<task-notification>") {
        let what = tag("summary").or_else(|| tag("status")).unwrap_or_default();
        return Some((Origin::Task, what));
    }
    if let Some(name) = tag("command-name") {
        let args = tag("command-args").unwrap_or_default();
        return Some((Origin::Command, format!("{name} {args}").trim().to_string()));
    }
    // "[Request interrupted by user]" and the like are not prompts
    if text.starts_with('[') && text.ends_with(']') {
        return None;
    }
    Some((Origin::Person, text))
}

/// Adds a tool call's step; the index of a step that waits for its result.
fn call(steps: &mut Vec<Step>, b: &Value) -> Option<usize> {
    let input = &b["input"];
    let s = |k: &str| input[k].as_str().unwrap_or_default().to_string();
    let step = match b["name"].as_str().unwrap_or_default() {
        "Read" | "Grep" | "Glob" | "ToolSearch" | "WebFetch" | "WebSearch" => {
            return explore(steps, input["file_path"].as_str());
        }
        "Bash" if read_only(&s("command")) => return explore(steps, None),
        "Bash" => {
            let desc = s("description");
            let text = if desc.is_empty() {
                clip(&s("command"))
            } else {
                desc
            };
            Step::Command {
                text,
                secs: None,
                failed: false,
            }
        }
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => Step::Edit {
            file: input["file_path"]
                .as_str()
                .or(input["notebook_path"].as_str())
                .unwrap_or_default()
                .to_string(),
            added: 0,
            removed: 0,
            created: false,
        },
        "AskUserQuestion" => Step::Ask {
            question: clip(
                input["questions"][0]["question"]
                    .as_str()
                    .unwrap_or_default(),
            ),
            answer: None,
            secs: None,
        },
        "Agent" | "Task" => Step::Agent {
            text: clip(&s("description")),
        },
        _ => return None,
    };
    steps.push(step);
    Some(steps.len() - 1)
}

/// Folds a read into the last step when it is a run of reads too.
fn explore(steps: &mut Vec<Step>, file: Option<&str>) -> Option<usize> {
    if !matches!(steps.last(), Some(Step::Explore { .. })) {
        steps.push(Step::Explore {
            calls: 0,
            files: Vec::new(),
        });
    }
    if let Some(Step::Explore { calls, files }) = steps.last_mut() {
        *calls += 1;
        if let Some(f) = file.filter(|f| !files.iter().any(|x| x == f)) {
            files.push(f.to_string());
        }
    }
    None
}

/// ponytail: a word list, not a shell parser; an unknown program counts as a command.
fn read_only(cmd: &str) -> bool {
    const READS: [&str; 14] = [
        "cat", "sed", "grep", "rg", "ls", "head", "tail", "wc", "find", "jq", "echo", "pwd",
        "stat", "du",
    ];
    const GIT_READS: [&str; 7] = ["status", "log", "diff", "show", "grep", "branch", "blame"];
    let parts = crate::extract::shell_commands(cmd);
    !parts.is_empty()
        && parts.iter().all(|c| {
            let w: Vec<&str> = c.split_whitespace().collect();
            let writes = c.contains('>') || (w.first() == Some(&"sed") && w.contains(&"-i"));
            !writes
                && match w.as_slice() {
                    ["cd", ..] => true,
                    ["git", sub, ..] => GIT_READS.contains(sub),
                    [prog, ..] => READS.contains(prog),
                    [] => true,
                }
        })
}

/// Fills step `i` from its result; an edit right after an edit of the same file joins it.
fn result(steps: &mut Vec<Step>, i: usize, b: &Value, tur: &Value, start: &str, ts: &str) {
    let failed = b["is_error"] == true;
    let took = secs_between(start, ts);
    if let Some(pr) = tur["gitOperation"]["pr"].as_object() {
        steps[i] = Step::Pr {
            number: pr.get("number").and_then(Value::as_u64).unwrap_or_default(),
            url: (pr.get("url").and_then(Value::as_str).unwrap_or_default()).to_string(),
            action: (pr.get("action").and_then(Value::as_str).unwrap_or_default()).to_string(),
        };
        return;
    }
    match &mut steps[i] {
        Step::Command {
            secs, failed: f, ..
        } => {
            *secs = Some(took.unwrap_or_default());
            *f = failed;
        }
        Step::Ask { answer, secs, .. } => {
            *secs = took;
            let text = match &b["content"] {
                Value::String(s) => s.clone(),
                c => c[0]["text"].as_str().unwrap_or_default().to_string(),
            };
            *answer = Some(clip(&picks(&text)));
        }
        Step::Edit {
            added,
            removed,
            created,
            ..
        } => {
            if failed {
                steps.remove(i);
                return;
            }
            *created = tur["type"] == "create";
            for h in tur["structuredPatch"].as_array().into_iter().flatten() {
                for l in h["lines"].as_array().into_iter().flatten() {
                    match l.as_str().and_then(|l| l.chars().next()) {
                        Some('+') => *added += 1,
                        Some('-') => *removed += 1,
                        _ => {}
                    }
                }
            }
            // a created file has no patch: its lines are the content
            if *created && *added == 0 {
                *added = tur["content"].as_str().map_or(0, |c| c.lines().count());
            }
            if i > 0 && i + 1 == steps.len() {
                if let (
                    Step::Edit {
                        file: prev,
                        added: pa,
                        removed: pr,
                        ..
                    },
                    Step::Edit {
                        file,
                        added,
                        removed,
                        ..
                    },
                ) = (&steps[i - 1], &steps[i])
                {
                    if prev == file {
                        let (a, r) = (pa + added, pr + removed);
                        steps.pop();
                        if let Some(Step::Edit { added, removed, .. }) = steps.last_mut() {
                            (*added, *removed) = (a, r);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Longest text kept: the feed shows one line, and the answer to `Request::Activity` must stay
/// far below the frame limit for a session of hundreds of turns.
const CLIP: usize = 200;

/// The first non-empty line, at most `CLIP` chars.
fn clip(s: &str) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    match line.char_indices().nth(CLIP) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}

/// An AskUserQuestion result (`… "Q"="A", "Q2"="A2". You can now …`) → `A · A2`; other text
/// as is.
fn picks(res: &str) -> String {
    let p: Vec<&str> = (res.split("\"=\"").skip(1))
        .filter_map(|s| s.split('"').next())
        .collect();
    if p.is_empty() {
        res.to_string()
    } else {
        p.join(" · ")
    }
}

fn secs_between(a: &str, b: &str) -> Option<u64> {
    let (a, b) = (crate::time::secs(a)?, crate::time::secs(b)?);
    Some(b.saturating_sub(a).max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: Value) -> String {
        v.to_string() + "\n"
    }

    fn user(ts: &str, content: Value) -> String {
        line(serde_json::json!({"type": "user", "timestamp": ts, "message": {"content": content}}))
    }

    fn tool(ts: &str, id: &str, name: &str, input: Value) -> String {
        line(
            serde_json::json!({"type": "assistant", "timestamp": ts, "message": {"content": [
                {"type": "tool_use", "id": id, "name": name, "input": input}
            ]}}),
        )
    }

    fn res(ts: &str, id: &str, err: bool, tur: Value) -> String {
        line(
            serde_json::json!({"type": "user", "timestamp": ts, "toolUseResult": tur,
            "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "is_error": err, "content": "x"}
            ]}}),
        )
    }

    #[test]
    fn folds_reads_and_keeps_what_matters() {
        let t = "2026-11-11T10:00:0";
        let data = [
            user(&format!("{t}0Z"), "fix it".into()),
            tool(&format!("{t}1Z"), "a", "Bash", serde_json::json!({"command": "cd /r && sed -n 1,9p x.rs | head"})),
            res(&format!("{t}1Z"), "a", false, Value::Null),
            tool(&format!("{t}2Z"), "b", "Read", serde_json::json!({"file_path": "/r/y.rs"})),
            tool(&format!("{t}2Z"), "c", "Edit", serde_json::json!({"file_path": "/r/y.rs"})),
            res(&format!("{t}3Z"), "c", false, serde_json::json!({"structuredPatch": [{"lines": ["+", "+", "-", " "]}]})),
            tool(&format!("{t}3Z"), "d", "Edit", serde_json::json!({"file_path": "/r/y.rs"})),
            res(&format!("{t}4Z"), "d", false, serde_json::json!({"structuredPatch": [{"lines": ["+"]}]})),
            tool(&format!("{t}4Z"), "e", "Bash", serde_json::json!({"command": "cargo test", "description": "Run tests"})),
            res(&format!("{t}9Z"), "e", true, Value::Null),
            tool(&format!("{t}9Z"), "w", "Write", serde_json::json!({"file_path": "/r/new.md"})),
            res(&format!("{t}9Z"), "w", false, serde_json::json!({"type": "create", "content": "a\nb\nc\n", "structuredPatch": []})),
            tool(&format!("{t}9Z"), "f", "Bash", serde_json::json!({"command": "gh pr create"})),
            res(&format!("{t}9Z"), "f", false, serde_json::json!({"gitOperation": {"pr": {"number": 7, "url": "u", "action": "created"}}})),
            tool(&format!("{t}9Z"), "g", "Bash", serde_json::json!({"command": "cargo build"})),
        ]
        .concat();
        let turns = turns(&data);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].from, Origin::Person);
        assert_eq!(
            turns[0].steps,
            vec![
                Step::Explore {
                    calls: 2,
                    files: vec!["/r/y.rs".into()]
                },
                Step::Edit {
                    file: "/r/y.rs".into(),
                    added: 3,
                    removed: 1,
                    created: false
                },
                Step::Command {
                    text: "Run tests".into(),
                    secs: Some(5),
                    failed: true
                },
                Step::Edit {
                    file: "/r/new.md".into(),
                    added: 3,
                    removed: 0,
                    created: true
                },
                Step::Pr {
                    number: 7,
                    url: "u".into(),
                    action: "created".into()
                },
                Step::Command {
                    text: "cargo build".into(),
                    secs: None,
                    failed: false
                },
            ]
        );
    }

    #[test]
    fn tells_commands_and_tasks_from_people() {
        let data = [
            user("2026-11-11T10:00:00Z", "<command-message>x</command-message>\n<command-name>/design</command-name>\n<command-args>pane</command-args>".into()),
            user("2026-11-11T10:01:00Z", "<task-notification>\n<status>completed</status>\n<summary>Agent \"Map code\" completed</summary>\n</task-notification>".into()),
            user("2026-11-11T10:02:00Z", "[Request interrupted by user]".into()),
        ]
        .concat();
        let t = turns(&data);
        let got: Vec<_> = t.iter().map(|t| (t.from, t.text.as_str())).collect();
        assert_eq!(
            got,
            [
                (Origin::Command, "/design pane"),
                (Origin::Task, "Agent \"Map code\" completed")
            ]
        );
    }

    /// Turns cross the protocol as JSON (`Request::Activity`): steps carry a `kind` tag.
    #[test]
    fn steps_have_a_kind_tag_on_the_wire() {
        let s = Step::Pr {
            number: 7,
            url: "u".into(),
            action: "created".into(),
        };
        let v = serde_json::to_value(&s).expect("serializes");
        assert_eq!(
            v,
            serde_json::json!({"kind": "pr", "number": 7, "url": "u", "action": "created"})
        );
        assert_eq!(serde_json::from_value::<Step>(v).expect("parses"), s);
        let o = serde_json::to_value(Origin::Task).expect("serializes");
        assert_eq!(o, serde_json::json!("task"));
    }

    #[test]
    fn texts_are_clipped_to_one_line_and_answers_to_the_picks() {
        assert_eq!(clip("\n  # Title  \nbody"), "# Title");
        let long = "я".repeat(CLIP + 5);
        assert_eq!(
            clip(&long).chars().count(),
            CLIP + 1,
            "CLIP chars and an ellipsis"
        );
        let res = "User has answered your questions: \"Где?\"=\"В ui.json\", \"Как?\"=\"Разделить\". You can now continue.";
        assert_eq!(picks(res), "В ui.json · Разделить");
        assert_eq!(picks("plain"), "plain");
    }

    #[test]
    fn shell_writes_are_not_reads() {
        assert!(read_only("cd /r && git log --oneline | head -3"));
        assert!(!read_only("sed -i '' s/a/b/ x"));
        assert!(!read_only("cat > x <<'EOF'\nhi\nEOF"));
        assert!(!read_only("cargo test"));
    }
}
