//! Claude Code backend implementation.

use super::{
    format_default_cmd_suffix, walk_files, ActivityInputs, AgentBackend, CliAdapter,
    ConversationStore, HeadlessEvent, HeadlessProtocol, HookAdapter, MoveBundle, TranscriptAdapter,
};
use crate::activity::{self, Activity, Subagent};
use crate::agent::{AgentCaps, AgentKind};
use crate::command_tracker::CommandTracker;
use crate::detect::{self, AgentSession, Marker};
use crate::extract::{
    is_image_path, transcript_files, ArtifactSink, McpGithubCall, TranscriptParser,
};
use crate::feed::{self, Feed};
use crate::pipeline::StepResult;
use crate::profiles::{DetectKind, Profile};
use crate::storage::{ClaudeStorage, ClientStorage};
use crate::store::Assignment;
use anyhow::Result;
use std::path::{Path, PathBuf};

pub(super) static BACKEND: ClaudeBackend = ClaudeBackend;

pub(super) struct ClaudeBackend;

impl AgentBackend for ClaudeBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn caps(&self) -> &'static AgentCaps {
        AgentKind::Claude.caps()
    }

    fn cli(&self) -> &'static dyn CliAdapter {
        &ClaudeCli
    }

    fn store(&self) -> Option<&'static dyn ConversationStore> {
        Some(&ClaudeStore)
    }

    fn transcript(&self) -> Option<&'static dyn TranscriptAdapter> {
        Some(&ClaudeTranscript)
    }

    fn headless(&self) -> Option<&'static dyn HeadlessProtocol> {
        Some(&ClaudeHeadless)
    }

    fn hooks(&self) -> Option<&'static dyn HookAdapter> {
        Some(&ClaudeHooks)
    }
}

struct ClaudeCli;

impl CliAdapter for ClaudeCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        format_default_cmd_suffix(AgentKind::Claude, assignment, fresh, |flag, _| flag)
    }

    fn model_args(&self, model: &str) -> Vec<String> {
        let m = model.trim();
        if m.is_empty() {
            Vec::new()
        } else {
            vec!["--model".into(), m.to_string()]
        }
    }

    fn headless_env(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("CLAUDE_CODE_ENTRYPOINT", "sdk-protoagent"),
            ("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true"),
        ]
    }

    fn headless_interactive_args(&self) -> &'static [&'static str] {
        AgentKind::Claude.headless_interactive_args()
    }
}

struct ClaudeStore;

impl ConversationStore for ClaudeStore {
    fn session_exists(&self, profile: &Profile, workdir: &str, session_id: &str) -> bool {
        detect::claude::session_exists(profile, workdir, session_id)
    }

    fn snapshot(&self, profile: &Profile, workdir: &str) -> Marker {
        detect::claude::snapshot(profile, workdir)
    }

    fn probe(&self, profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
        detect::claude::probe(profile, workdir, before)
    }

    fn list_sessions(&self, profile: &Profile, workdir: &str) -> Vec<AgentSession> {
        detect::claude::list_sessions(profile, workdir)
    }

    fn delete_session(&self, profile: &Profile, workdir: &str, id: &str) -> Result<()> {
        detect::claude::delete_session(profile, workdir, id)
    }

    fn session_titles(
        &self,
        profile: &Profile,
        sessions: &[(&str, &str)],
    ) -> Vec<(String, String)> {
        detect::claude::session_titles(profile, sessions)
    }

    fn session_turns(&self, profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
        detect::claude::session_turns(profile, sessions)
    }

    fn transcript_path_for_detect(
        &self,
        detect_dir: &str,
        _detect_db: &str,
        cwd: &str,
        session_id: &str,
    ) -> Option<PathBuf> {
        Some(detect::claude_transcript(detect_dir, cwd, session_id))
    }

    fn move_bundle(&self) -> Option<&'static dyn MoveBundle> {
        Some(&ClaudeMoveBundle)
    }
}

struct ClaudeMoveBundle;

impl MoveBundle for ClaudeMoveBundle {
    fn supports_profile(&self, profile: &Profile) -> bool {
        profile.detect.kind == DetectKind::FileGlob
    }

    fn verify_source(&self, profile: &Profile, cwd: &str, sid: &str) -> Result<()> {
        let t = detect::claude_transcript(&profile.detect.dir, cwd, sid);
        anyhow::ensure!(t.exists(), "transcript {} not found", t.display());
        Ok(())
    }

    fn byte_size(&self, profile: &Profile, cwd: &str, sid: &str) -> u64 {
        let t = detect::claude_transcript(&profile.detect.dir, cwd, sid);
        transcript_files(&t)
            .iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum()
    }

    fn export(&self, profile: &Profile, cwd: &str, sid: &str, out_dir: &Path) -> Result<()> {
        let t = detect::claude_transcript(&profile.detect.dir, cwd, sid);
        let parent = t.parent().unwrap_or(Path::new("/"));
        for f in transcript_files(&t) {
            let rel = f.strip_prefix(parent)?;
            let to = out_dir.join(rel);
            std::fs::create_dir_all(to.parent().unwrap_or(out_dir))?;
            std::fs::copy(&f, &to)?;
        }
        Ok(())
    }

    fn ensure_target_absent(&self, profile: &Profile, cwd: &str, sid: &str) -> Result<()> {
        let convo = detect::claude_dir(&profile.detect.dir, cwd);
        anyhow::ensure!(
            !convo.join(format!("{sid}.jsonl")).exists(),
            "conversation {sid} already exists on this node"
        );
        Ok(())
    }

    fn import(&self, profile: &Profile, cwd: &str, _sid: &str, from_dir: &Path) -> Result<()> {
        let convo = detect::claude_dir(&profile.detect.dir, cwd);
        for f in walk_files(from_dir) {
            let to = convo.join(f.strip_prefix(from_dir)?);
            std::fs::create_dir_all(to.parent().unwrap_or(&convo))?;
            std::fs::copy(&f, &to)?;
        }
        Ok(())
    }
}

/// Tools whose input names files the agent made or handed to the user, and the keys that
/// hold them: a string path or an array of them. A new tool is one row.
const FILE_ARGS: &[(&str, &str)] = &[
    ("Write", "file_path"),
    ("Edit", "file_path"),
    ("MultiEdit", "file_path"),
    ("NotebookEdit", "notebook_path"),
    ("SendUserFile", "files"),
];

/// The file paths `input` of a call to `tool` names, per [`FILE_ARGS`].
fn file_args<'a>(tool: &'a str, input: &'a serde_json::Value) -> impl Iterator<Item = &'a str> {
    FILE_ARGS
        .iter()
        .filter(move |(t, _)| *t == tool)
        .flat_map(move |(_, k)| match &input[*k] {
            serde_json::Value::Array(a) => a.iter().filter_map(|f| f.as_str()).collect(),
            f => f.as_str().into_iter().collect::<Vec<_>>(),
        })
}

/// The tool result as plain text.
fn result_text(b: &serde_json::Value) -> String {
    match &b["content"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(a) => a
            .iter()
            .filter_map(|x| x["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn claude_bg_task_id(res: &str) -> Option<&str> {
    for marker in [
        "Command was moved to the background (ID: ",
        "Command running in background with ID: ",
    ] {
        if let Some((_, rest)) = res.split_once(marker) {
            if let Some(id) = rest
                .split([' ', ')', '\n', '\r', '.', ','])
                .next()
                .filter(|s| !s.is_empty())
            {
                return Some(id);
            }
        }
    }
    None
}

fn xml_tag<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let (_, after) = s.split_once(&open)?;
    let (inner, _) = after.split_once(&close)?;
    Some(inner.trim())
}

fn read_tail_256k(path: &str) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_READ: u64 = 256 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > MAX_READ {
        file.seek(SeekFrom::Start(len - MAX_READ)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[derive(Clone)]
enum ClaudeCallKind {
    Shell { command: String },
    McpGithub(McpGithubCall),
    TaskRead { task_id: String },
}

#[derive(Clone)]
struct ClaudeCall {
    cwd: String,
    kind: ClaudeCallKind,
}

#[derive(Clone, Default)]
struct ClaudeArtifactParser {
    cmds: CommandTracker<ClaudeCall>,
}

impl TranscriptParser for ClaudeArtifactParser {
    fn feed(&mut self, data: &str, sink: &mut ArtifactSink) {
        for line in data.lines() {
            if !line.contains("\"user\"") && !line.contains("\"assistant\"") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let role = v["type"].as_str().unwrap_or_default();
            if !matches!(role, "user" | "assistant") {
                continue;
            }
            let ts = v["timestamp"].as_str().unwrap_or_default();
            let single;
            let blocks = match &v["message"]["content"] {
                serde_json::Value::String(s) => {
                    single = [serde_json::json!({"type": "text", "text": s})];
                    &single[..]
                }
                serde_json::Value::Array(a) => &a[..],
                _ => continue,
            };
            for b in blocks {
                match b["type"].as_str() {
                    Some("text") if role == "assistant" => {
                        let text = b["text"].as_str().unwrap_or_default();
                        sink.record_assistant_text(text, ts);
                    }
                    // a person spoke (or a background task-notification arrived)
                    Some("text") => {
                        let text = b["text"].as_str().unwrap_or_default();
                        if text.trim_start().starts_with("<task-notification>") {
                            let task_id = xml_tag(text, "task-id");
                            let tool_use_id = xml_tag(text, "tool-use-id");
                            let call = task_id
                                .and_then(|id| self.cmds.complete_deferred(id))
                                .or_else(|| {
                                    tool_use_id.and_then(|id| self.cmds.complete_deferred(id))
                                });
                            if let Some(call) = call {
                                if let ClaudeCallKind::Shell { command } = call.kind {
                                    let output = xml_tag(text, "result")
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .or_else(|| {
                                            xml_tag(text, "output-file").and_then(read_tail_256k)
                                        })
                                        .unwrap_or_default();
                                    let failed =
                                        xml_tag(text, "status").is_some_and(|s| s != "completed");
                                    sink.record_shell_result(
                                        &command, &call.cwd, &output, failed, ts,
                                    );
                                }
                            }
                            continue;
                        }
                        sink.end_turn();
                    }
                    Some("tool_use") => {
                        let name = b["name"].as_str().unwrap_or_default();
                        let input = &b["input"];
                        let image = input["file_path"]
                            .as_str()
                            .filter(|f| name == "Read" && is_image_path(f));
                        sink.record_tool_use(image);
                        // a relative path is the session's cwd (`Path::join` keeps an absolute one)
                        let cwd = Path::new(v["cwd"].as_str().unwrap_or_default());
                        for f in file_args(name, input) {
                            let p = cwd.join(f);
                            let p = p.to_string_lossy();
                            sink.record_file(&p, ts, false);
                        }
                        if let Some(id) = b["id"].as_str() {
                            let cwd = v["cwd"].as_str().unwrap_or_default().to_string();
                            let kind = if let Some(command) = input["command"].as_str() {
                                Some(ClaudeCallKind::Shell {
                                    command: command.to_string(),
                                })
                            } else if let Some(call) = McpGithubCall::parse(name, input) {
                                Some(ClaudeCallKind::McpGithub(call))
                            } else if matches!(name, "TaskOutput" | "BashOutput") {
                                input["task_id"]
                                    .as_str()
                                    .or_else(|| input["bash_id"].as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(|tid| ClaudeCallKind::TaskRead {
                                        task_id: tid.to_string(),
                                    })
                            } else {
                                None
                            };
                            if let Some(kind) = kind {
                                self.cmds.insert(id, ClaudeCall { cwd, kind });
                            }
                        }
                    }
                    Some("tool_result") => {
                        let id = b["tool_use_id"].as_str().unwrap_or_default();
                        let res = result_text(b);
                        let failed = b["is_error"].as_bool().unwrap_or(false);
                        if !failed {
                            if let Some(task_id) = claude_bg_task_id(&res) {
                                if self.cmds.defer(id, task_id) {
                                    continue;
                                }
                            }
                        }
                        let Some(call) = self.cmds.complete(id) else {
                            continue;
                        };
                        match call.kind {
                            ClaudeCallKind::Shell { command } => {
                                sink.record_shell_result(&command, &call.cwd, &res, failed, ts);
                            }
                            ClaudeCallKind::McpGithub(call) => {
                                sink.record_mcp_github(&call, &res, failed, ts);
                            }
                            ClaudeCallKind::TaskRead { task_id } => {
                                if let Some(bg) = self.cmds.peek_deferred(&task_id) {
                                    if let ClaudeCallKind::Shell { command } = &bg.kind {
                                        sink.record_shell_result(
                                            command, &bg.cwd, &res, failed, ts,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn box_clone(&self) -> Box<dyn TranscriptParser> {
        Box::new(self.clone())
    }
}

struct ClaudeTranscript;

impl TranscriptAdapter for ClaudeTranscript {
    fn read_activity(&self, data: &str) -> Activity {
        activity::read(data)
    }

    fn subagents(&self, path: &Path) -> Vec<Subagent> {
        activity::subagents(path)
    }

    fn new_artifact_parser(&self) -> Box<dyn TranscriptParser> {
        Box::new(ClaudeArtifactParser::default())
    }

    fn new_activity_scanner(&self) -> Box<dyn activity::ActivityScanner> {
        Box::new(activity::ClaudeActivityScanner::new(false))
    }

    fn format(&self) -> crate::extract::TranscriptFormat {
        crate::extract::TranscriptFormat::Claude
    }

    fn artifact_watch_files(&self, path: &Path) -> Vec<PathBuf> {
        transcript_files(path)
    }

    fn subagent_artifact_files(&self, path: &Path) -> Vec<PathBuf> {
        transcript_files(path).into_iter().skip(1).collect()
    }

    fn activity_inputs(&self, path: &Path) -> ActivityInputs {
        ActivityInputs {
            files: transcript_files(path),
            ..Default::default()
        }
    }

    fn subagent_counts(
        &self,
        transcript: &Path,
        _detect_db: &str,
        _session_id: &str,
        active_within: std::time::Duration,
    ) -> Option<(u64, u64)> {
        let dir = crate::paths::claude_subagents_dir(transcript);
        Some(crate::stats::subagent_counts(&dir, active_within))
    }

    fn storage(&self) -> &'static dyn ClientStorage {
        &ClaudeStorage
    }
}

struct ClaudeHeadless;

impl HeadlessProtocol for ClaudeHeadless {
    fn parse_event_value(
        &self,
        v: &serde_json::Value,
        capture_init: bool,
    ) -> Option<HeadlessEvent> {
        if v["event"].is_string() {
            return None;
        }
        match v["type"].as_str() {
            Some("system") if capture_init && v["subtype"].as_str() == Some("init") => v
                ["session_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| HeadlessEvent::Init(s.to_string())),
            Some("user" | "assistant" | "stream_event") => Some(HeadlessEvent::TurnStart),
            Some("control_request" | "control_cancel_request" | "control_response") => {
                match feed::control(v)? {
                    feed::Control::Ask {
                        request_id,
                        tool_name,
                    } => Some(HeadlessEvent::Ask(request_id, tool_name)),
                    feed::Control::Cancel { request_id } => Some(HeadlessEvent::Cancel(request_id)),
                    feed::Control::Reply { request_id, result } => {
                        Some(HeadlessEvent::Reply(request_id, result))
                    }
                }
            }
            Some("result") => {
                let msg = v["result"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or_default()
                    .trim();
                Some(HeadlessEvent::TurnEnd(msg.chars().take(120).collect()))
            }
            _ => None,
        }
    }

    fn apply_feed_value(&self, feed: &mut Feed, ev: &serde_json::Value, line: &str) {
        if ev["event"].is_string() {
            return;
        }
        feed::apply_claude(feed, ev, line);
    }

    fn parse_step_result(&self, line: &str) -> Option<StepResult> {
        if !line.contains("\"result\"") {
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v["type"] != "result" {
            return None;
        }
        Some(StepResult {
            subtype: v["subtype"].as_str().unwrap_or_default().into(),
            is_error: v["is_error"] == true,
            cost_usd: v["total_cost_usd"].as_f64().unwrap_or_default(),
            turns: v["num_turns"].as_u64().unwrap_or_default(),
            secs: v["duration_ms"].as_u64().unwrap_or_default() / 1000,
            denials: v["permission_denials"].as_array().map_or(0, Vec::len),
        })
    }

    fn user_message_with_images(&self, text: &str, images: &[(String, String)]) -> String {
        AgentKind::Claude.headless_user_message_with_images(text, images)
    }

    fn encode_permission(
        &self,
        decision: &protoagent_protocol::PermissionDecision,
    ) -> Option<serde_json::Value> {
        let v = decision.to_legacy_claude();
        (!v.is_null()).then_some(v)
    }

    fn encode_control(
        &self,
        control: &protoagent_protocol::SessionControl,
    ) -> Option<serde_json::Value> {
        let v = control.to_legacy_claude();
        (!v.is_null()).then_some(v)
    }
}

struct ClaudeHooks;

impl HookAdapter for ClaudeHooks {
    fn placeholder(&self) -> &'static str {
        "{hooks}"
    }

    fn expand(&self) -> String {
        crate::profiles::claude_hooks()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_protocol::{PermissionDecision, SessionControl};

    #[test]
    fn claude_backend_rejects_acp_only_permission_and_control_variants() {
        let hp = BACKEND.headless().expect("claude headless backend");
        assert!(hp
            .encode_permission(&PermissionDecision::SelectOption {
                option_id: "0".into(),
            })
            .is_none());
        assert!(hp.encode_control(&SessionControl::Compact).is_none());
        assert!(hp
            .encode_control(&SessionControl::Steer {
                text: "focus".into(),
            })
            .is_none());
        assert!(hp
            .encode_permission(&PermissionDecision::Deny {
                message: "no".into(),
                interrupt: false,
            })
            .is_some());
        assert!(hp.encode_control(&SessionControl::Interrupt).is_some());
    }
}
