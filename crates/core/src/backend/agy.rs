//! Antigravity CLI (`agy`) backend implementation.

use super::{
    format_default_cmd_suffix, walk_files, AgentBackend, CliAdapter, ConversationStore,
    HeadlessEvent, HeadlessProtocol, MoveBundle, TranscriptAdapter,
};
use crate::activity::{self, Activity, Subagent};
use crate::agent::{AgentCaps, AgentKind};
use crate::detect::{self, AgentSession, Marker};
use crate::extract::TranscriptFormat;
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
}

struct AgyCli;

impl CliAdapter for AgyCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        format_default_cmd_suffix(AgentKind::Agy, assignment, fresh, |flag, args| {
            // Agy print/headless pipeline steps (`--output-format ...`) take `-p <prompt>`
            // instead of interactive `-i <prompt>`.
            if flag == "-i" && args.iter().any(|a| a == "--output-format") {
                "-p"
            } else {
                flag
            }
        })
    }

    fn headless_interactive_args(&self) -> &'static [&'static str] {
        AgentKind::Agy.headless_interactive_args()
    }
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

    fn transcript_path(&self, _profile: &Profile, _cwd: &str, session_id: &str) -> Option<PathBuf> {
        Some(crate::paths::agy_transcript_path(session_id))
    }

    fn move_bundle(&self) -> Option<&'static dyn MoveBundle> {
        Some(&AgyMoveBundle)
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

struct AgyTranscript;

impl TranscriptAdapter for AgyTranscript {
    fn format(&self) -> TranscriptFormat {
        TranscriptFormat::Agy
    }

    fn read_activity(&self, data: &str) -> Activity {
        activity::agy::read(data)
    }

    fn subagents(&self, path: &Path) -> Vec<Subagent> {
        activity::agy::subagents(path)
    }

    fn activity_files(&self, path: &Path) -> Vec<PathBuf> {
        let mut v = vec![path.to_path_buf()];
        v.extend(activity::agy::subagent_transcript_paths(path));
        v
    }

    fn storage(&self) -> &'static dyn ClientStorage {
        &AgyStorage
    }
}

struct AgyHeadless;

impl HeadlessProtocol for AgyHeadless {
    fn parse_event(&self, line: &str, capture_init: bool) -> Option<HeadlessEvent> {
        let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        let ev = v["event"].as_str()?;
        match ev {
            "init" if capture_init => v["conversation_id"]
                .as_str()
                .or_else(|| v["init"]["conversation_id"].as_str())
                .filter(|s| !s.is_empty())
                .map(|s| HeadlessEvent::Init(s.to_string())),
            "user" | "assistant" | "tool_call" | "planner_response" => {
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

    fn apply_feed_line(&self, feed: &mut Feed, line: &str) {
        let Ok(ev) = serde_json::from_str::<serde_json::Value>(line) else {
            return;
        };
        if !ev["event"].is_string() {
            return;
        }
        feed::agy::apply(feed, &ev, line);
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
