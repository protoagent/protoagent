//! Session summary: a line or two a small model writes from the session's Activity feed. The
//! inspector shows it in place of the session header (`ui/SPEC.md` §4.5).
//!
//! The daemon makes one when a client asks for it (`Request::Project { summarize }`) and the
//! session has gone quiet: its transcript changed since the last summary and has not been
//! written to for `QUIET`. A running agent writes every few seconds, so a quiet transcript is a
//! finished turn or a question waiting for the person.

use crate::activity::{Activity, Origin, Step};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The model that writes summaries: cheap and quick; a summary costs about $0.003.
pub const MODEL: &str = "claude-haiku-5-5";

/// Cheap/fast Antigravity model used for summaries when `agy` runs them.
pub const AGY_MODEL: &str = "Gemini 3.8 Flash (Low)";

/// How long a transcript must stay unwritten before its session counts as quiet.
pub const QUIET: Duration = Duration::from_secs(60);

/// Longest digest sent to the model; a long session keeps its latest turns.
const DIGEST_MAX: usize = 30_000;

/// Checked on the owner's sessions (`research/context-permissions.md` era): without the last
/// sentence the model invented PR states the feed does not have.
const PROMPT: &str =
    "Below is the activity feed of a single coding-agent session: turns in order, each \
with the user prompt, notable steps, and the first line of the agent's answer. Write a summary \
in English: one or two short sentences, no longer than 150 characters total — what the session is \
about and where it currently stands. State only what is directly in the feed: only mention PR \
status (merged or not) if it is written there. No preamble, no markdown, no commit hashes.\n\n";

/// A summary as stored in `<id>.summary.json` and sent in the project snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub text: String,
    /// RFC 3339 of when it was made
    pub at: String,
    /// the transcript it was made from
    #[serde(default)]
    pub stamp: Stamp,
}

/// A transcript's (mtime, size): an append in the same mtime tick still changes the size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub mtime_ns: u64,
    pub size: u64,
}

/// A session whose summary is due.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Job {
    pub workdir: PathBuf,
    pub id: String,
    pub transcript: PathBuf,
    pub kind: crate::agent::AgentKind,
}

/// `<workdir>/.protoagent/assignments/<id>.summary.json`
pub fn path(workdir: &Path, id: &str) -> PathBuf {
    workdir
        .join(crate::store::ASSIGNMENTS_DIR)
        .join(format!("{id}.summary.json"))
}

pub fn load(workdir: &Path, id: &str) -> Option<Summary> {
    serde_json::from_slice(&std::fs::read(path(workdir, id)).ok()?).ok()
}

/// The transcript's stamp and mtime; None when it is missing.
pub fn stamp_of(transcript: &Path) -> Option<(Stamp, SystemTime)> {
    let m = std::fs::metadata(transcript).ok()?;
    let modified = m.modified().ok()?;
    let mtime_ns = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((
        Stamp {
            mtime_ns,
            size: m.len(),
        },
        modified,
    ))
}

/// A new summary is due: the transcript changed since `prev` was made and has been quiet since.
pub fn due(prev: Option<&Summary>, stamp: Stamp, modified: SystemTime, now: SystemTime) -> bool {
    prev.is_none_or(|s| s.stamp != stamp) && now >= modified + QUIET
}

/// The feed as text for the model: per turn who asked what, the notable steps, the answer.
pub fn digest(a: &Activity) -> String {
    let mut out = Vec::new();
    for t in &a.turns {
        let who = match t.from {
            Origin::Person => "User",
            Origin::Command => "Command",
            Origin::Task => "Background task",
        };
        out.push(format!(
            "[{}] {who}: {}",
            t.at.get(5..16).unwrap_or(""),
            t.text
        ));
        let mut files: Vec<&str> = vec![];
        for s in &t.steps {
            match s {
                Step::Edit { file, .. } => {
                    let f = file.rsplit('/').next().unwrap_or(file);
                    if !files.contains(&f) {
                        files.push(f);
                    }
                }
                Step::Pr { number, action, .. } => out.push(format!("  PR #{number} {action}")),
                Step::Ask {
                    question, answer, ..
                } => out.push(format!(
                    "  Question: {question} → {}",
                    answer.as_deref().unwrap_or("awaiting answer")
                )),
                Step::Command {
                    text, failed: true, ..
                } => out.push(format!("  Command failed: {text}")),
                Step::Agent { text } => out.push(format!("  Subagent: {text}")),
                Step::Denied { text, .. } => out.push(format!("  Denied: {text}")),
                Step::Interrupted => out.push("  Interrupted by user".into()),
                _ => {}
            }
        }
        if !files.is_empty() {
            out.push(format!("  Edits: {}", files.join(", ")));
        }
        if let Some(a) = &t.answer {
            out.push(format!("  Answer: {a}"));
        }
    }
    let text = out.join("\n");
    // the latest turns matter most: cut from the front, at a turn's start (`\n[` is ASCII, so
    // the cut never splits a character)
    match text.len().checked_sub(DIGEST_MAX) {
        Some(over) => match text.as_bytes()[over..].windows(2).position(|w| w == b"\n[") {
            Some(i) => text[over + i + 1..].to_string(),
            None => String::new(),
        },
        None => text,
    }
}

/// `claude -p` for one summary: no tools needed, nothing saved as a session of its own.
pub fn command() -> std::process::Command {
    let mut c = std::process::Command::new("claude");
    c.args([
        "-p",
        "--model",
        MODEL,
        "--output-format",
        "json",
        "--max-turns",
        "1",
        "--permission-mode",
        "dontAsk",
        "--no-session-persistence",
    ]);
    c
}

/// `agy -p` for one summary: print mode, fast flash model, slash commands disabled, bounded time.
pub fn agy_command(prompt: &str) -> std::process::Command {
    let mut c = std::process::Command::new("agy");
    crate::detect::strip_agy_env(&mut c);
    c.args([
        "-p",
        prompt,
        "--model",
        AGY_MODEL,
        "--output-format",
        "json",
        "--disable-slash-commands",
        "--print-timeout",
        "30s",
    ]);
    c
}

/// Parses `agy -p --output-format json` stdout into `(summary_text, optional_conversation_id)`.
fn parse_agy_response(stdout: &[u8]) -> Result<(String, Option<String>)> {
    let v: serde_json::Value = serde_json::from_slice(stdout).context("agy answer")?;
    let status = v["status"]
        .as_str()
        .or_else(|| v["result"]["status"].as_str())
        .unwrap_or_default();
    if status.eq_ignore_ascii_case("ERROR") || v["is_error"] == true {
        bail!("agy: {}", if status.is_empty() { "error" } else { status });
    }
    let text = v["response"]
        .as_str()
        .or_else(|| v["result"]["response"].as_str())
        .unwrap_or_default()
        .trim();
    if text.is_empty() {
        bail!("agy: empty response");
    }
    let cid = v["conversation_id"]
        .as_str()
        .or_else(|| v["result"]["conversation_id"].as_str())
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .map(String::from);
    Ok((text.to_string(), cid))
}

fn run_claude(prompt: &str) -> Result<String> {
    use std::io::Write;
    let mut cmd = command();
    // a folder of its own: the project's CLAUDE.md and hooks are not the summary's business
    cmd.current_dir(std::env::temp_dir())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let out = protoagent_sys::spawn_own(&mut cmd, |mut child| {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(prompt.as_bytes())?;
        }
        child.wait_with_output()
    })
    .context("cannot start claude")?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).context("claude answer")?;
    let text = v["result"].as_str().unwrap_or_default().trim();
    if v["is_error"] == true || text.is_empty() {
        bail!("claude: {}", v["subtype"].as_str().unwrap_or("no result"));
    }
    Ok(text.to_string())
}

fn run_agy(prompt: &str) -> Result<String> {
    let mut cmd = agy_command(prompt);
    cmd.current_dir(std::env::temp_dir());
    let out = protoagent_sys::output(&mut cmd).context("cannot start agy")?;
    if !out.status.success() {
        bail!("agy exited with {}", out.status);
    }
    let (text, cid) = parse_agy_response(&out.stdout)?;
    if let Some(cid) = cid {
        let mut clean = std::process::Command::new("agy");
        crate::detect::strip_agy_env(&mut clean);
        clean.args(["conversations", "clean", "--yes", &cid]);
        let _ = protoagent_sys::output(&mut clean);
    }
    Ok(text)
}

/// Offline fallback for `agy` sessions: reads `title` / `preview` from the sibling
/// `conversation_summaries.db` (four levels above `brain/<id>/.system_generated/logs/transcript.jsonl`).
pub(crate) fn agy_db_fallback(transcript: &Path) -> Option<String> {
    let brain_id_dir = transcript.parent()?.parent()?.parent()?;
    let conv_id = brain_id_dir.file_name()?.to_str()?;
    let brain_dir = brain_id_dir.parent()?;
    if brain_dir.file_name()?.to_str()? != "brain" {
        return None;
    }
    let db = brain_dir.parent()?.join("conversation_summaries.db");
    crate::detect::agy_summary_text(&db.to_string_lossy(), conv_id)
}

/// Runs `primary`, then `fallback`, then an optional offline fallback.
fn run_summary_chain(
    prompt: &str,
    primary: impl FnOnce(&str) -> Result<String>,
    fallback: impl FnOnce(&str) -> Result<String>,
    offline: impl FnOnce() -> Option<String>,
) -> Result<String> {
    primary(prompt)
        .or_else(|_| fallback(prompt))
        .or_else(|e| offline().ok_or(e))
}

/// Default summarizer: tries `claude` first, falling back to `agy`.
pub(crate) fn summarize_default(prompt: &str) -> Result<String> {
    run_summary_chain(prompt, run_claude, run_agy, || None)
}

/// Antigravity summarizer: tries `agy` first, falls back to `claude`, then `conversation_summaries.db`.
pub(crate) fn summarize_agy(prompt: &str, transcript: &Path) -> Result<String> {
    run_summary_chain(prompt, run_agy, run_claude, || agy_db_fallback(transcript))
}

/// Makes and saves the summary of `job`; dispatches summarization through the agent backend
/// (so it may spawn a CLI and take seconds).
pub fn make(job: &Job) -> Result<Summary> {
    let (stamp, _) = stamp_of(&job.transcript).context("no transcript")?;
    let data = std::fs::read_to_string(&job.transcript)?;
    let feed = crate::activity::read_for(job.kind, &data);
    if feed.turns.is_empty() {
        bail!("no turns");
    }
    let prompt = format!("{PROMPT}{}", digest(&feed));
    let text = crate::backend::backend(job.kind).summarize(&prompt, &job.transcript)?;
    let s = Summary {
        text,
        at: protoagent_protocol::now_rfc3339(),
        stamp,
    };
    crate::paths::atomic_write(
        &path(&job.workdir, &job.id),
        &serde_json::to_vec_pretty(&s)?,
    )?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Turn;

    fn turn(text: &str, steps: Vec<Step>, answer: &str) -> Turn {
        Turn {
            from: Origin::Person,
            text: text.into(),
            at: "2026-11-15T10:20:00Z".into(),
            steps,
            answer: Some(answer.into()),
            secs: 1,
            input: 0,
            output: 0,
        }
    }

    #[test]
    fn digest_keeps_what_the_model_needs() {
        let a = Activity {
            turns: vec![turn(
                "fix it",
                vec![
                    Step::Edit {
                        file: "/r/a.rs".into(),
                        added: 1,
                        removed: 0,
                        created: false,
                    },
                    Step::Edit {
                        file: "/r/a.rs".into(),
                        added: 1,
                        removed: 0,
                        created: false,
                    },
                    Step::Pr {
                        number: 7,
                        url: "u".into(),
                        action: "created".into(),
                    },
                    Step::Command {
                        text: "cargo test".into(),
                        secs: Some(3),
                        failed: false,
                    },
                ],
                "done",
            )],
            ..Default::default()
        };
        assert_eq!(
            digest(&a),
            "[11-15T10:20] User: fix it\n  PR #7 created\n  Edits: a.rs\n  Answer: done"
        );
    }

    #[test]
    fn a_long_digest_keeps_the_latest_turns() {
        let a = Activity {
            turns: (0..2000)
                // Cyrillic: a byte-offset cut would land inside a character
                .map(|i| turn(&format!("промпт {i}"), vec![], "ок"))
                .collect(),
            ..Default::default()
        };
        let d = digest(&a);
        assert!(d.len() <= DIGEST_MAX, "{}", d.len());
        assert!(
            d.starts_with("[11-15"),
            "cut at a turn's start: {}",
            &d[..40]
        );
        assert!(d.ends_with("промпт 1999\n  Answer: ок"));
    }

    #[test]
    fn due_after_a_change_and_a_quiet_minute() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let stamp = Stamp {
            mtime_ns: 1,
            size: 10,
        };
        let made = Summary {
            stamp,
            ..Default::default()
        };
        assert!(
            !due(None, stamp, t0, t0 + Duration::from_secs(59)),
            "still writing"
        );
        assert!(due(None, stamp, t0, t0 + QUIET), "quiet, never summarized");
        assert!(
            !due(Some(&made), stamp, t0, t0 + QUIET * 10),
            "nothing changed"
        );
        let grown = Stamp { size: 11, ..stamp };
        assert!(
            due(Some(&made), grown, t0, t0 + QUIET),
            "the transcript grew"
        );
    }

    #[test]
    fn the_command_saves_no_session_and_uses_no_tools() {
        let c = command();
        let args: Vec<_> = c
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        for a in ["-p", "--no-session-persistence", MODEL, "dontAsk"] {
            assert!(args.iter().any(|x| x == a), "{a} in {args:?}");
        }
    }

    #[test]
    fn agy_command_uses_flash_json_and_disables_slash_commands() {
        let c = agy_command("hello");
        let args: Vec<_> = c
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        for a in [
            "-p",
            "hello",
            "--model",
            AGY_MODEL,
            "--output-format",
            "json",
            "--disable-slash-commands",
        ] {
            assert!(args.iter().any(|x| x == a), "{a} in {args:?}");
        }
    }

    #[test]
    fn parse_agy_response_handles_direct_nested_and_error_payloads() {
        let (text, cid) = parse_agy_response(
            br#"{"conversation_id":"cid-1","status":"SUCCESS","response":"  Fixed bug.  "}"#,
        )
        .unwrap();
        assert_eq!(text, "Fixed bug.");
        assert_eq!(cid.as_deref(), Some("cid-1"));

        let (text2, cid2) = parse_agy_response(
            br#"{"result":{"conversation_id":"cid-2","status":"SUCCESS","response":"Done"}}"#,
        )
        .unwrap();
        assert_eq!(text2, "Done");
        assert_eq!(cid2.as_deref(), Some("cid-2"));

        assert!(parse_agy_response(br#"{"status":"ERROR","response":"boom"}"#).is_err());
        assert!(parse_agy_response(br#"{"status":"SUCCESS","response":"   "}"#).is_err());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn agy_db_fallback_reads_title_from_conversation_summaries() {
        let root = std::env::temp_dir().join(format!("pa-agy-sum-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("brain/conv-123/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        std::fs::write(&transcript, b"").unwrap();

        let db = root.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT
            );
            INSERT INTO conversation_summaries VALUES ('conv-123', 'Refactor parser', 'first msg');",
        )
        .unwrap();
        drop(conn);

        assert_eq!(
            agy_db_fallback(&transcript).as_deref(),
            Some("Refactor parser")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn run_summary_chain_tries_primary_then_fallback_then_offline() {
        assert_eq!(
            run_summary_chain(
                "p",
                |_| Ok("primary".into()),
                |_| panic!("fallback should not run"),
                || panic!("offline should not run"),
            )
            .unwrap(),
            "primary"
        );
        assert_eq!(
            run_summary_chain(
                "p",
                |_| bail!("primary failed"),
                |_| Ok("fallback".into()),
                || panic!("offline should not run"),
            )
            .unwrap(),
            "fallback"
        );
        assert_eq!(
            run_summary_chain(
                "p",
                |_| bail!("primary failed"),
                |_| bail!("fallback failed"),
                || Some("offline".into()),
            )
            .unwrap(),
            "offline"
        );
        assert!(run_summary_chain(
            "p",
            |_| bail!("primary failed"),
            |_| bail!("fallback failed"),
            || None,
        )
        .is_err());
    }
}
