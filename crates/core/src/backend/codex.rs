//! OpenAI Codex CLI backend implementation.

use super::{
    format_default_cmd_suffix, AgentBackend, CliAdapter, ConversationStore, HeadlessEvent,
    HeadlessProtocol, HookAdapter, TranscriptAdapter,
};
use crate::activity::{self, Activity, Subagent};
use crate::agent::{AgentCaps, AgentKind};
use crate::command_tracker::CommandTracker;
use crate::detect::{self, AgentSession, Marker, TitlesAndTurns};
use crate::extract::{ArtifactSink, McpGithubCall, TranscriptParser};
use crate::feed::Feed;
use crate::pipeline::StepResult;
use crate::profiles::Profile;
use crate::storage::{ClientStorage, CodexStorage};
use crate::store::Assignment;
use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(super) static BACKEND: CodexBackend = CodexBackend;

pub(super) struct CodexBackend;

impl AgentBackend for CodexBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn caps(&self) -> &'static AgentCaps {
        AgentKind::Codex.caps()
    }

    fn cli(&self) -> &'static dyn CliAdapter {
        &CodexCli
    }

    fn store(&self) -> Option<&'static dyn ConversationStore> {
        Some(&CodexStore)
    }

    fn transcript(&self) -> Option<&'static dyn TranscriptAdapter> {
        Some(&CodexTranscript)
    }

    fn headless(&self) -> Option<&'static dyn HeadlessProtocol> {
        Some(&CodexHeadless)
    }

    fn hooks(&self) -> Option<&'static dyn HookAdapter> {
        Some(&CodexHooks)
    }
}

struct CodexCli;

impl CliAdapter for CodexCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        format_default_cmd_suffix(AgentKind::Codex, assignment, fresh, |flag, _| flag)
    }

    fn model_args(&self, model: &str) -> Vec<String> {
        let m = model.trim();
        if m.is_empty() {
            Vec::new()
        } else {
            vec!["--model".into(), m.to_string()]
        }
    }

    fn validate_session_id(&self, session_id: &str) -> Result<()> {
        // `codex resume <id>`: an id like `--last` would be read as a flag; reject whitespace
        // and control characters too so IDs stay safe across shell and RPC boundaries.
        anyhow::ensure!(
            !session_id.starts_with('-')
                && !session_id
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace()),
            "invalid Codex session id: {session_id:?}"
        );
        Ok(())
    }
}

struct CodexStore;

impl ConversationStore for CodexStore {
    fn session_exists(&self, profile: &Profile, workdir: &str, session_id: &str) -> bool {
        detect::codex::session_exists(profile, workdir, session_id)
    }

    fn snapshot(&self, profile: &Profile, workdir: &str) -> Marker {
        detect::codex::snapshot(profile, workdir)
    }

    fn probe(&self, profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
        detect::codex::probe(profile, workdir, before)
    }

    fn list_sessions(&self, profile: &Profile, workdir: &str) -> Vec<AgentSession> {
        detect::codex::list_sessions(profile, workdir)
    }

    fn delete_session(&self, profile: &Profile, workdir: &str, id: &str) -> Result<()> {
        detect::codex::delete_session(profile, workdir, id)
    }

    fn session_titles(
        &self,
        profile: &Profile,
        sessions: &[(&str, &str)],
    ) -> Vec<(String, String)> {
        detect::codex::session_titles(profile, sessions)
    }

    fn session_turns(&self, profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
        detect::codex::session_turns(profile, sessions)
    }

    fn session_titles_and_turns(
        &self,
        profile: &Profile,
        sessions: &[(&str, &str)],
    ) -> TitlesAndTurns {
        detect::codex::session_titles_and_turns(profile, sessions)
    }

    fn transcript_path_for_detect(
        &self,
        detect_dir: &str,
        _detect_db: &str,
        _cwd: &str,
        session_id: &str,
    ) -> Option<PathBuf> {
        detect::codex_transcript_in(detect_dir, session_id)
    }
}

#[derive(Clone)]
enum CodexCall {
    Shell(String),
    SessionStdin(String),
    McpGithub(McpGithubCall),
}

#[derive(Clone, Default)]
struct CodexArtifactParser {
    cwd: String,
    cmds: CommandTracker<CodexCall>,
}

impl TranscriptParser for CodexArtifactParser {
    fn feed(&mut self, data: &str, sink: &mut ArtifactSink) {
        use crate::activity::codex::{
            codex_message_text, codex_output_failed, codex_running_session_id, codex_session_id,
            codex_shell_cmd,
        };
        for line in data.lines() {
            // Fast pre-filter: skip lines that cannot carry session_meta, response_item or
            // event_msg, and skip high-volume token_count events without JSON parsing.
            if (!line.contains("\"session_meta\"")
                && !line.contains("\"response_item\"")
                && !line.contains("\"event_msg\""))
                || (line.contains("\"event_msg\"")
                    && (line.contains("\"type\":\"token_count\"")
                        || line.contains("\"type\": \"token_count\"")))
            {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let ts = v["timestamp"].as_str().unwrap_or_default();
            let p = &v["payload"];
            match v["type"].as_str() {
                Some("session_meta") => {
                    if let Some(cwd) = p["cwd"].as_str().filter(|s| !s.is_empty()) {
                        self.cwd = cwd.to_string();
                    }
                }
                Some("response_item") => match p["type"].as_str() {
                    Some("function_call" | "custom_tool_call") => {
                        sink.record_tool_use(None);
                        let name = p["name"].as_str().unwrap_or_default();
                        let call_id = p["call_id"].as_str().unwrap_or_default();
                        let raw_args = p["arguments"]
                            .as_str()
                            .or_else(|| p["input"].as_str())
                            .unwrap_or_default();
                        if name == "apply_patch" {
                            let patch = serde_json::from_str::<serde_json::Value>(raw_args)
                                .ok()
                                .and_then(|j| {
                                    j["patch"]
                                        .as_str()
                                        .or_else(|| j["input"].as_str())
                                        .map(String::from)
                                })
                                .unwrap_or_else(|| raw_args.to_string());
                            for pl in patch.lines() {
                                let (is_add, rel) =
                                    if let Some(r) = pl.strip_prefix("*** Add File: ") {
                                        (true, r.trim())
                                    } else if let Some(r) = pl.strip_prefix("*** Update File: ") {
                                        (false, r.trim())
                                    } else {
                                        continue;
                                    };
                                if rel.is_empty() {
                                    continue;
                                }
                                let rel = rel.trim_start_matches("./");
                                let full = if rel.starts_with('/') || self.cwd.is_empty() {
                                    rel.to_string()
                                } else {
                                    format!("{}/{}", self.cwd.trim_end_matches('/'), rel)
                                };
                                sink.record_file(&full, ts, is_add);
                            }
                        } else if matches!(name, "shell" | "exec_command" | "shell_command")
                            && !call_id.is_empty()
                        {
                            if let Some(cmd) = codex_shell_cmd(raw_args, &p["arguments"]) {
                                self.cmds.insert(call_id, CodexCall::Shell(cmd));
                            }
                        } else if name == "write_stdin" && !call_id.is_empty() {
                            if let Some(sid) = codex_session_id(raw_args, &p["arguments"]) {
                                self.cmds.insert(call_id, CodexCall::SessionStdin(sid));
                            }
                        } else if !call_id.is_empty() {
                            let parsed_args;
                            let args_val = if p["arguments"].is_object() {
                                Some(&p["arguments"])
                            } else {
                                parsed_args =
                                    serde_json::from_str::<serde_json::Value>(raw_args).ok();
                                parsed_args.as_ref()
                            };
                            if let Some(args) = args_val {
                                if let Some(call) = McpGithubCall::parse(name, args) {
                                    self.cmds.insert(call_id, CodexCall::McpGithub(call));
                                }
                            }
                        }
                    }
                    Some("function_call_output" | "custom_tool_call_output") => {
                        let call_id = p["call_id"].as_str().unwrap_or_default();
                        let output = p["output"].as_str().unwrap_or_default();
                        if let Some(sid) = codex_running_session_id(output) {
                            self.cmds.defer(call_id, sid);
                            sink.record_command_output(output, ts);
                        } else if let Some(call) = self.cmds.complete(call_id) {
                            match call {
                                CodexCall::Shell(cmd) => {
                                    let is_err = codex_output_failed(output);
                                    sink.record_shell_result(&cmd, &self.cwd, output, is_err, ts);
                                }
                                CodexCall::SessionStdin(sid) => {
                                    let finished = output.contains("Process exited with code ");
                                    let bg = if finished {
                                        self.cmds.complete_deferred(&sid)
                                    } else {
                                        self.cmds.peek_deferred(&sid).cloned()
                                    };
                                    if let Some(CodexCall::Shell(cmd)) = bg {
                                        let is_err = codex_output_failed(output);
                                        sink.record_shell_result(
                                            &cmd, &self.cwd, output, is_err, ts,
                                        );
                                    } else {
                                        sink.record_command_output(output, ts);
                                    }
                                }
                                CodexCall::McpGithub(call) => {
                                    let is_err = codex_output_failed(output);
                                    sink.record_mcp_github(&call, output, is_err, ts);
                                }
                            }
                        } else {
                            sink.record_command_output(output, ts);
                        }
                    }
                    Some("message") => match p["role"].as_str() {
                        Some("assistant") => {
                            if let Some(text) = codex_message_text(&p["content"]) {
                                sink.record_assistant_text(&text, ts);
                            }
                        }
                        Some("user") => sink.end_turn(),
                        _ => {}
                    },
                    _ => {}
                },
                Some("event_msg") => match p["type"].as_str() {
                    Some("user_message") => sink.end_turn(),
                    Some("agent_message") => {
                        if let Some(msg) = p["message"].as_str().filter(|s| !s.trim().is_empty()) {
                            sink.record_assistant_text(msg, ts);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    fn box_clone(&self) -> Box<dyn TranscriptParser> {
        Box::new(self.clone())
    }
}

struct CodexTranscript;

impl TranscriptAdapter for CodexTranscript {
    fn read_activity(&self, data: &str) -> Activity {
        activity::codex::read(data)
    }

    fn subagents(&self, _path: &Path) -> Vec<Subagent> {
        Vec::new()
    }

    fn new_artifact_parser(&self) -> Box<dyn TranscriptParser> {
        Box::new(CodexArtifactParser::default())
    }

    fn new_activity_scanner(&self) -> Box<dyn activity::ActivityScanner> {
        Box::new(activity::codex::CodexActivityScanner::default())
    }

    fn format(&self) -> crate::extract::TranscriptFormat {
        crate::extract::TranscriptFormat::Codex
    }

    fn storage(&self) -> &'static dyn ClientStorage {
        &CodexStorage
    }
}

struct CodexHeadless;

impl HeadlessProtocol for CodexHeadless {
    fn parse_event_value(&self, _v: &Value, _capture_init: bool) -> Option<HeadlessEvent> {
        None
    }

    fn apply_feed_line(&self, feed: &mut Feed, line: &str) {
        crate::feed::acp::apply(feed, line);
    }

    fn apply_feed_value(&self, feed: &mut Feed, _ev: &Value, line: &str) {
        crate::feed::acp::apply(feed, line);
    }

    fn parse_step_result(&self, line: &str) -> Option<StepResult> {
        super::parse_canonical_step_result(line)
    }

    fn user_message_with_images(&self, text: &str, images: &[(String, String)]) -> String {
        AgentKind::Codex.headless_user_message_with_images(text, images)
    }
}

struct CodexHooks;

impl HookAdapter for CodexHooks {
    fn placeholder(&self) -> &'static str {
        "{codex_hooks}"
    }

    fn expand(&self) -> String {
        crate::profiles::codex_hooks()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_validate_session_id_allows_safe_ids_and_rejects_flags_whitespace_control() {
        let cli = CodexCli;
        assert!(cli.validate_session_id("").is_ok());
        assert!(cli
            .validate_session_id("0195f0a2-3b4c-7d8e-9f01-23456789abcd")
            .is_ok());
        assert!(cli.validate_session_id("thread_123").is_ok());
        assert!(cli.validate_session_id("--last").is_err());
        assert!(cli.validate_session_id("-x").is_err());
        assert!(cli.validate_session_id("has space").is_err());
        assert!(cli.validate_session_id("bad\tid").is_err());
        assert!(cli.validate_session_id("bad\nid").is_err());
        assert!(cli.validate_session_id("bad\x00id").is_err());
    }
}
