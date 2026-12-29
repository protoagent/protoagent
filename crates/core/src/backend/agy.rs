//! Antigravity CLI (`agy`) backend implementation.

use super::{
    format_default_cmd_suffix, walk_files, AgentBackend, CliAdapter, ConversationStore,
    HeadlessEvent, HeadlessProtocol, MoveBundle, TranscriptAdapter,
};
use crate::activity::{self, Activity, Subagent};
use crate::agent::{AgentCaps, AgentKind};
use crate::command_tracker::CommandTracker;
use crate::detect::{self, AgentSession, Marker};
use crate::extract::{
    agy_artifact_files, is_image_path, ArtifactSink, McpGithubCall, TranscriptParser,
};
use crate::feed::{self, Feed};
use crate::pipeline::StepResult;
use crate::profiles::{DetectKind, Profile};
use crate::storage::{AgyStorage, ClientStorage};
use crate::store::Assignment;
use anyhow::Result;
use std::path::{Path, PathBuf};

/// Metadata row exported from `agy`'s `conversation_summaries.db`.
const AGY_SUMMARY_FILE: &str = "summary.json";

pub(super) static BACKEND: AgyBackend = AgyBackend;

pub(super) struct AgyBackend;

impl AgentBackend for AgyBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Agy
    }

    fn caps(&self) -> &'static AgentCaps {
        AgentKind::Agy.caps()
    }

    fn cli(&self) -> &'static dyn CliAdapter {
        &AgyCli
    }

    fn store(&self) -> Option<&'static dyn ConversationStore> {
        Some(&AgyStore)
    }

    fn transcript(&self) -> Option<&'static dyn TranscriptAdapter> {
        Some(&AgyTranscript)
    }

    fn headless(&self) -> Option<&'static dyn HeadlessProtocol> {
        Some(&AgyHeadless)
    }

    fn catalog(
        &self,
        home: &Path,
        workdir: Option<&Path>,
    ) -> Option<protoagent_protocol::AgentCatalog> {
        let cache = home.join("cache/agy-models.json");
        let models = detect::agy::load_cached_agy_models(&cache).unwrap_or_default();
        let custom_agents = detect::agy::agy_custom_agents(workdir);
        Some(protoagent_protocol::AgentCatalog {
            kind: AgentKind::Agy,
            models,
            custom_agents,
        })
    }

    fn catalog_stale(&self, home: &Path) -> bool {
        let cache = home.join("cache/agy-models.json");
        detect::agy::agy_models_stale(&cache, detect::agy::AGY_MODEL_CACHE_TTL)
    }

    fn refresh_catalog(&self, home: &Path) -> Result<()> {
        let cache = home.join("cache/agy-models.json");
        detect::agy::refresh_agy_models(&cache)?;
        Ok(())
    }

    fn summarize(&self, prompt: &str, transcript: &Path) -> Result<String> {
        crate::summary::summarize_agy(prompt, transcript)
    }

    fn summary_fallback(&self, transcript: &Path) -> Option<String> {
        crate::summary::agy_db_fallback(transcript)
    }
}

struct AgyCli;

impl CliAdapter for AgyCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        let mut out = format_default_cmd_suffix(AgentKind::Agy, assignment, fresh, |flag, args| {
            // Agy print/headless pipeline steps (`--output-format ...`) take `-p <prompt>`
            // instead of interactive `-i <prompt>`.
            if flag == "-i" && args.iter().any(|a| a == "--output-format") {
                "-p"
            } else {
                flag
            }
        });
        if let Some(settings) = worktree_trust(assignment) {
            out.push_str(" --settings ");
            out.push_str(&crate::budgets::shell_quote(&settings));
        }
        out
    }

    fn model_args(&self, model: &str) -> Vec<String> {
        let m = model.trim();
        if m.is_empty() {
            Vec::new()
        } else {
            vec!["--model".into(), m.to_string()]
        }
    }

    fn headless_interactive_args(&self) -> &'static [&'static str] {
        AgentKind::Agy.headless_interactive_args()
    }
}

/// Session-only `--settings` JSON that trusts the worktree of a pipeline step. `agy` asks "Do you
/// trust the contents of this project?" in every new folder, also with
/// `--dangerously-skip-permissions` and a trusted main repository, and an unattended step stalls
/// there. The human confirmed the pipeline's commands before the run; `settings.json` stays as is.
/// None outside a run's own worktree, for a headless step (it does not ask) and when the step
/// passes its own `--settings`.
fn worktree_trust(a: &Assignment) -> Option<String> {
    let own_settings = |arg: &String| arg == "--settings" || arg.starts_with("--settings=");
    if a.run.is_empty() || a.worktree.is_empty() || a.headless || a.args.iter().any(own_settings) {
        return None;
    }
    // agy compares paths as text: under a symlink it may see either spelling
    let mut paths = vec![a.worktree.clone()];
    if let Ok(real) = Path::new(&a.worktree).canonicalize() {
        let real = real.to_string_lossy().into_owned();
        if real != a.worktree {
            paths.push(real);
        }
    }
    Some(serde_json::json!({ "trustedWorkspaces": paths }).to_string())
}

struct AgyStore;

impl ConversationStore for AgyStore {
    fn session_exists(&self, profile: &Profile, _workdir: &str, session_id: &str) -> bool {
        #[cfg(feature = "sqlite")]
        {
            detect::agy::session_exists(&profile.detect.db, session_id)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = session_id;
            detect::warn_no_sqlite(profile);
            false
        }
    }

    fn snapshot(&self, profile: &Profile, workdir: &str) -> Marker {
        #[cfg(feature = "sqlite")]
        {
            detect::agy::snapshot(&profile.detect.db, workdir)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = workdir;
            detect::warn_no_sqlite(profile);
            Marker::default()
        }
    }

    fn probe(&self, profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
        #[cfg(feature = "sqlite")]
        {
            let _ = profile;
            detect::agy::probe(workdir, before)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = (workdir, before);
            Err(detect::no_sqlite(profile))
        }
    }

    fn list_sessions(&self, profile: &Profile, workdir: &str) -> Vec<AgentSession> {
        #[cfg(feature = "sqlite")]
        {
            detect::agy::list_sessions(&profile.detect.db, workdir)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = workdir;
            detect::warn_no_sqlite(profile);
            Vec::new()
        }
    }

    fn delete_session(&self, _profile: &Profile, _workdir: &str, id: &str) -> Result<()> {
        detect::agy::delete_session(id)
    }

    fn session_titles(
        &self,
        profile: &Profile,
        sessions: &[(&str, &str)],
    ) -> Vec<(String, String)> {
        #[cfg(feature = "sqlite")]
        {
            detect::agy::session_titles(&profile.detect.db, sessions)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = sessions;
            detect::warn_no_sqlite(profile);
            Vec::new()
        }
    }

    fn session_turns(&self, _profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
        detect::agy::session_turns(sessions)
    }

    fn transcript_path_for_detect(
        &self,
        _detect_dir: &str,
        detect_db: &str,
        _cwd: &str,
        session_id: &str,
    ) -> Option<PathBuf> {
        Some(
            detect::agy_data_dir_from_db(detect_db)
                .join("brain")
                .join(session_id)
                .join(".system_generated/logs/transcript.jsonl"),
        )
    }

    fn move_bundle(&self) -> Option<&'static dyn MoveBundle> {
        Some(&AgyMoveBundle)
    }

    fn supports_pid_session_id(&self) -> bool {
        true
    }

    fn session_id_for_pid(&self, pid: i32, detect_db: &str) -> Option<String> {
        let data_dir = detect::agy_data_dir_from_db(detect_db);
        detect::agy_session_id_for_pid(pid, &data_dir)
    }
}

struct AgyMoveBundle;

impl MoveBundle for AgyMoveBundle {
    fn supports_profile(&self, profile: &Profile) -> bool {
        profile.detect.kind == DetectKind::Agy
    }

    fn verify_source(&self, profile: &Profile, _cwd: &str, sid: &str) -> Result<()> {
        let data_dir = detect::agy_data_dir_from_db(&profile.detect.db);
        let db = data_dir.join("conversations").join(format!("{sid}.db"));
        let brain = data_dir.join("brain").join(sid);
        anyhow::ensure!(
            db.exists() || brain.exists(),
            "conversation {sid} not found under {}",
            data_dir.display()
        );
        Ok(())
    }

    fn byte_size(&self, profile: &Profile, _cwd: &str, sid: &str) -> u64 {
        let data_dir = detect::agy_data_dir_from_db(&profile.detect.db);
        let db = data_dir.join("conversations").join(format!("{sid}.db"));
        let brain = data_dir.join("brain").join(sid);
        let mut total = std::fs::metadata(&db).map_or(0, |m| m.len());
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        total += std::fs::metadata(&wal).map_or(0, |m| m.len());
        total += walk_files(&brain)
            .iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum::<u64>();
        total
    }

    fn export(&self, profile: &Profile, _cwd: &str, sid: &str, out_dir: &Path) -> Result<()> {
        let data_dir = detect::agy_data_dir_from_db(&profile.detect.db);
        let db = data_dir.join("conversations").join(format!("{sid}.db"));
        let brain = data_dir.join("brain").join(sid);
        if db.exists() {
            let dst = out_dir.join("conversations").join(format!("{sid}.db"));
            detect::agy_snapshot_db(&db, &dst)?;
        }
        for f in walk_files(&brain) {
            let rel = f.strip_prefix(&brain)?;
            let to = out_dir.join("brain").join(sid).join(rel);
            std::fs::create_dir_all(to.parent().unwrap_or(out_dir))?;
            std::fs::copy(&f, &to)?;
        }
        if let Some(summary) =
            detect::agy_export_summary(&data_dir.join("conversation_summaries.db"), sid)
        {
            std::fs::create_dir_all(out_dir)?;
            std::fs::write(
                out_dir.join(AGY_SUMMARY_FILE),
                serde_json::to_vec_pretty(&summary)?,
            )?;
        }
        Ok(())
    }

    fn ensure_target_absent(&self, profile: &Profile, _cwd: &str, sid: &str) -> Result<()> {
        let data_dir = detect::agy_data_dir_from_db(&profile.detect.db);
        let db = data_dir.join("conversations").join(format!("{sid}.db"));
        anyhow::ensure!(
            !db.exists(),
            "conversation {sid} already exists on this node"
        );
        Ok(())
    }

    fn import(&self, profile: &Profile, cwd: &str, sid: &str, from_dir: &Path) -> Result<()> {
        let data_dir = detect::agy_data_dir_from_db(&profile.detect.db);
        let src_db = from_dir.join("conversations").join(format!("{sid}.db"));
        if src_db.exists() {
            let dst_db = data_dir.join("conversations").join(format!("{sid}.db"));
            std::fs::create_dir_all(dst_db.parent().unwrap_or(&data_dir))?;
            std::fs::copy(&src_db, &dst_db)?;
        }
        let src_brain = from_dir.join("brain").join(sid);
        for f in walk_files(&src_brain) {
            let rel = f.strip_prefix(&src_brain)?;
            let to = data_dir.join("brain").join(sid).join(rel);
            std::fs::create_dir_all(to.parent().unwrap_or(&data_dir))?;
            std::fs::copy(&f, &to)?;
        }
        let summary_path = from_dir.join(AGY_SUMMARY_FILE);
        if let Ok(bytes) = std::fs::read(&summary_path) {
            if let Ok(summary) = serde_json::from_slice(&bytes) {
                detect::agy_import_summary(
                    &data_dir.join("conversation_summaries.db"),
                    sid,
                    cwd,
                    &summary,
                );
            }
        }
        Ok(())
    }
}

const AGY_NON_SHELL_MAX: usize = 64;

#[derive(Clone, Default)]
struct AgyArtifactParser {
    cmds: CommandTracker<String>,
    non_shell: std::collections::VecDeque<Option<McpGithubCall>>,
}

impl TranscriptParser for AgyArtifactParser {
    fn feed(&mut self, data: &str, sink: &mut ArtifactSink) {
        use crate::activity::agy::{
            parse_bg_task_id, parse_bg_task_results, parse_exit_code, unquote_arg,
        };
        for line in data.lines() {
            if !line.contains("PLANNER_RESPONSE")
                && !line.contains("GENERIC")
                && !line.contains("SYSTEM_MESSAGE")
                && !line.contains("USER_INPUT")
            {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let ts = v["created_at"].as_str().unwrap_or_default();
            match v["type"].as_str() {
                Some("PLANNER_RESPONSE") => {
                    let calls = v["tool_calls"].as_array();
                    if let Some(calls) = calls.filter(|c| !c.is_empty()) {
                        for tc in calls {
                            let name = tc["name"].as_str().unwrap_or_default();
                            let args = &tc["args"];
                            let image = if matches!(name, "read_file" | "view_file") {
                                let p = unquote_arg(&args["Path"]);
                                (!p.is_empty() && is_image_path(&p)).then_some(p)
                            } else {
                                None
                            };
                            sink.record_tool_use(image.as_deref());
                            if matches!(name, "edit_file" | "write_file") {
                                let p = unquote_arg(&args["Path"]);
                                sink.record_file(&p, ts, name == "write_file");
                            } else if name == "run_command" {
                                let cmd = unquote_arg(&args["CommandLine"]);
                                if !cmd.is_empty() {
                                    self.cmds.push_fifo(cmd);
                                }
                            } else {
                                if self.non_shell.len() >= AGY_NON_SHELL_MAX {
                                    self.non_shell.pop_front();
                                }
                                self.non_shell
                                    .push_back(McpGithubCall::parse_agy(name, args));
                            }
                        }
                    }
                    if let Some(content) = v["content"].as_str() {
                        if !content.trim().is_empty() && calls.is_none_or(Vec::is_empty) {
                            sink.record_assistant_text(content, ts);
                        }
                    }
                }
                Some("GENERIC") => {
                    if let Some(content) = v["content"].as_str() {
                        let exit_code = v["exit_code"]
                            .as_i64()
                            .and_then(|c| i32::try_from(c).ok())
                            .or_else(|| parse_exit_code(content));
                        if let Some(code) = exit_code {
                            if let Some(cmd) = self.cmds.complete_fifo() {
                                sink.record_shell_result(&cmd, "", content, code != 0, ts);
                                continue;
                            }
                        } else if content.contains("Tool is running as a background task") {
                            if let Some(id) = parse_bg_task_id(content) {
                                self.cmds.defer_fifo(id);
                            } else {
                                self.cmds.drop_fifo();
                            }
                            sink.record_command_output(content, ts);
                            continue;
                        } else if content.contains("Encountered error in tool execution") {
                            if let Some(entry) = self.non_shell.pop_front() {
                                if let Some(call) = entry {
                                    sink.record_mcp_github(&call, content, true, ts);
                                }
                                continue;
                            }
                            self.cmds.drop_fifo();
                            sink.record_command_output(content, ts);
                            continue;
                        } else if let Some(entry) = self.non_shell.pop_front() {
                            if let Some(call) = entry {
                                sink.record_mcp_github(&call, content, false, ts);
                            }
                            continue;
                        }
                        sink.record_command_output(content, ts);
                    }
                }
                Some("SYSTEM_MESSAGE") => {
                    if let Some(content) = v["content"].as_str() {
                        for (task_id, body) in parse_bg_task_results(content) {
                            if let (Some(cmd), Some(code)) =
                                (self.cmds.complete_deferred(task_id), parse_exit_code(body))
                            {
                                sink.record_shell_result(&cmd, "", body, code != 0, ts);
                                continue;
                            }
                            sink.record_command_output(body, ts);
                        }
                    }
                }
                Some("USER_INPUT") => {
                    self.non_shell.clear();
                    sink.end_turn();
                }
                _ => {}
            }
        }
    }

    fn box_clone(&self) -> Box<dyn TranscriptParser> {
        Box::new(self.clone())
    }
}

struct AgyTranscript;

impl TranscriptAdapter for AgyTranscript {
    fn read_activity(&self, data: &str) -> Activity {
        activity::agy::read(data)
    }

    fn subagents(&self, path: &Path) -> Vec<Subagent> {
        activity::agy::subagents(path)
    }

    fn new_artifact_parser(&self) -> Box<dyn TranscriptParser> {
        Box::new(AgyArtifactParser::default())
    }

    fn new_activity_scanner(&self) -> Box<dyn activity::ActivityScanner> {
        Box::new(activity::agy::AgyActivityScanner::default())
    }

    fn format(&self) -> crate::extract::TranscriptFormat {
        crate::extract::TranscriptFormat::Agy
    }

    fn artifact_watch_files(&self, path: &Path) -> Vec<PathBuf> {
        let mut v = vec![path.to_path_buf()];
        v.extend(activity::agy::subagent_transcript_paths(path));
        v.extend(agy_artifact_files(path));
        v
    }

    fn subagent_artifact_files(&self, path: &Path) -> Vec<PathBuf> {
        activity::agy::subagent_transcript_paths(path)
    }

    fn extra_artifact_files(&self, path: &Path) -> Vec<PathBuf> {
        agy_artifact_files(path)
    }

    fn activity_files(&self, path: &Path) -> Vec<PathBuf> {
        let mut v = vec![path.to_path_buf()];
        v.extend(activity::agy::subagent_transcript_paths(path));
        v
    }

    fn subagent_counts(
        &self,
        _transcript: &Path,
        detect_db: &str,
        session_id: &str,
        active_within: std::time::Duration,
    ) -> Option<(u64, u64)> {
        let db = detect::agy_data_dir_from_db(detect_db).join("conversation_summaries.db");
        Some(detect::agy_subagent_counts(
            &db.to_string_lossy(),
            session_id,
            active_within,
        ))
    }

    fn storage(&self) -> &'static dyn ClientStorage {
        &AgyStorage
    }
}

struct AgyHeadless;

impl HeadlessProtocol for AgyHeadless {
    fn parse_event_value(
        &self,
        v: &serde_json::Value,
        capture_init: bool,
    ) -> Option<HeadlessEvent> {
        let ev = v["event"].as_str()?;
        match ev {
            "init" if capture_init => v["conversation_id"]
                .as_str()
                .or_else(|| v["init"]["conversation_id"].as_str())
                .filter(|s| !s.is_empty())
                .map(|s| HeadlessEvent::Init(s.to_string())),
            "user" | "assistant" | "tool_call" | "planner_response" | "step_update" => {
                Some(HeadlessEvent::TurnStart)
            }
            "result" => {
                let msg = v["result"]["response"]
                    .as_str()
                    .or_else(|| v["response"].as_str())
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
        if !ev["event"].is_string() {
            return;
        }
        feed::agy::apply(feed, ev, line);
    }

    fn parse_step_result(&self, line: &str) -> Option<StepResult> {
        if !line.contains("\"result\"") {
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v["event"] != "result" {
            return None;
        }
        let r = &v["result"];
        let is_error = r["status"] == "ERROR";
        let subtype = r["finished_reason"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(if is_error { "error" } else { "success" })
            .to_string();
        Some(StepResult {
            subtype,
            is_error,
            cost_usd: 0.0,
            turns: r["num_turns"].as_u64().unwrap_or_default(),
            secs: r["duration_seconds"].as_f64().unwrap_or_default().round() as u64,
            denials: r["denials"].as_array().map_or(0, Vec::len),
        })
    }

    fn user_message_with_images(&self, text: &str, images: &[(String, String)]) -> String {
        AgentKind::Agy.headless_user_message_with_images(text, images)
    }
}
