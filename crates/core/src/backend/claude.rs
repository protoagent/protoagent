//! Claude Code backend implementation.

use super::{
    format_default_cmd_suffix, walk_files, AgentBackend, CliAdapter, ConversationStore,
    HeadlessEvent, HeadlessProtocol, HookAdapter, MoveBundle, TranscriptAdapter,
};
use crate::activity::{self, Activity, Subagent};
use crate::agent::{AgentCaps, AgentKind};
use crate::detect::{self, AgentSession, Marker};
use crate::extract::{transcript_files, TranscriptFormat};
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

    fn transcript_path(&self, profile: &Profile, cwd: &str, session_id: &str) -> Option<PathBuf> {
        Some(detect::claude_transcript(
            &profile.detect.dir,
            cwd,
            session_id,
        ))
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

struct ClaudeTranscript;

impl TranscriptAdapter for ClaudeTranscript {
    fn format(&self) -> TranscriptFormat {
        TranscriptFormat::Claude
    }

    fn read_activity(&self, data: &str) -> Activity {
        activity::read(data)
    }

    fn subagents(&self, path: &Path) -> Vec<Subagent> {
        activity::subagents(path)
    }

    fn activity_files(&self, path: &Path) -> Vec<PathBuf> {
        transcript_files(path)
    }

    fn storage(&self) -> &'static dyn ClientStorage {
        &ClaudeStorage
    }
}

struct ClaudeHeadless;

impl HeadlessProtocol for ClaudeHeadless {
    fn parse_event(&self, line: &str, capture_init: bool) -> Option<HeadlessEvent> {
        let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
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
                match feed::control(&v)? {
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

    fn apply_feed_line(&self, feed: &mut Feed, line: &str) {
        let Ok(ev) = serde_json::from_str::<serde_json::Value>(line) else {
            return;
        };
        if ev["event"].is_string() {
            return;
        }
        feed::apply_claude(feed, &ev, line);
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
        Some(decision.to_legacy_claude())
    }

    fn encode_control(
        &self,
        control: &protoagent_protocol::SessionControl,
    ) -> Option<serde_json::Value> {
        Some(control.to_legacy_claude())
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
