//! Client-specific on-disk storage measurement for the inspector Resources tab.
//!
//! Each backend registers its [`ClientStorage`] implementation via
//! [`crate::backend::AgentBackend::storage`]; [`measure`] and [`legacy_tmp`] delegate through
//! [`crate::backend::backend`].
//!
//! # Example
//!
//! ```
//! use protoagent_core::agent::AgentKind;
//! use protoagent_core::storage::{measure, SessionStorageCtx};
//!
//! let ctx = SessionStorageCtx {
//!     cwd: "/tmp/nonexistent-project",
//!     agent_session_id: "",
//!     detect_dir: "",
//!     detect_db: "",
//! };
//! assert!(measure(AgentKind::Agy, &ctx).is_empty());
//! ```

use std::path::{Path, PathBuf};

use protoagent_protocol::{StorageEntry, StorageKind};

use crate::agent::AgentKind;

/// Inputs needed by a [`ClientStorage`] implementation to locate a session's files on disk.
#[derive(Debug, Clone, Copy)]
pub struct SessionStorageCtx<'a> {
    /// Working directory of the session (worktree if any, otherwise project workdir).
    pub cwd: &'a str,
    /// Agent-assigned conversation/session identifier.
    pub agent_session_id: &'a str,
    /// Profile's `detect.dir` template (used by Claude and Codex).
    pub detect_dir: &'a str,
    /// Profile's `detect.db` path (used by Agy and OpenCode).
    pub detect_db: &'a str,
}

/// Strategy for measuring client-specific on-disk storage of a single session.
pub trait ClientStorage {
    /// Returns all existing storage locations and their byte sizes for the given session.
    fn measure(&self, ctx: &SessionStorageCtx<'_>) -> Vec<StorageEntry>;

    /// Selects the `(path, bytes)` pair used to populate legacy `SessionInfo::tmp_dir` /
    /// `tmp_bytes` for backwards compatibility with older UI clients.
    fn legacy_tmp(&self, entries: &[StorageEntry]) -> Option<(String, u64)> {
        entries
            .iter()
            .find(|e| e.kind == StorageKind::Temp)
            .map(|e| (e.path.clone(), e.bytes))
    }
}

/// Storage layout for Claude Code sessions (`<detect_dir>/<sid>.jsonl`, `<sid>/`, and `/tmp`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeStorage;

impl ClientStorage for ClaudeStorage {
    fn measure(&self, ctx: &SessionStorageCtx<'_>) -> Vec<StorageEntry> {
        let mut out = Vec::new();
        let transcript =
            crate::detect::claude_transcript(ctx.detect_dir, ctx.cwd, ctx.agent_session_id);
        let companion_dir = transcript.with_extension("");
        let has_transcript = transcript.is_file();
        let has_companion = companion_dir.is_dir();

        if has_transcript || has_companion {
            let bytes = file_len(&transcript)
                + if has_companion {
                    crate::stats::dir_size(&companion_dir)
                } else {
                    0
                };
            let (path, is_dir) = if has_transcript {
                (&transcript, false)
            } else {
                (&companion_dir, true)
            };
            out.push(StorageEntry {
                kind: StorageKind::Conversation,
                label: "Transcript & subagents".into(),
                path: path.display().to_string(),
                bytes,
                is_dir,
            });
        }

        let tmp = crate::stats::claude_tmp_dir(ctx.cwd, ctx.agent_session_id);
        if tmp.is_dir() {
            out.push(StorageEntry {
                kind: StorageKind::Temp,
                label: "Temp folder".into(),
                path: tmp.display().to_string(),
                bytes: crate::stats::dir_size(&tmp),
                is_dir: true,
            });
        }

        out
    }
}

/// Storage layout for Antigravity CLI (`agy`) sessions:
/// - `brain/<id>/`: artifacts, `.system_generated/`, `.user_uploaded/`, and `scratch/`
/// - `conversations/<id>.db` (+ `-wal` / `-shm` sidecars)
#[derive(Debug, Clone, Copy, Default)]
pub struct AgyStorage;

impl ClientStorage for AgyStorage {
    fn measure(&self, ctx: &SessionStorageCtx<'_>) -> Vec<StorageEntry> {
        let mut out = Vec::new();
        let data_dir = crate::detect::agy_data_dir_from_db(ctx.detect_db);

        let brain_dir = data_dir.join("brain").join(ctx.agent_session_id);
        if brain_dir.is_dir() {
            out.push(StorageEntry {
                kind: StorageKind::Artifacts,
                label: "Brain & artifacts".into(),
                path: brain_dir.display().to_string(),
                bytes: crate::stats::dir_size(&brain_dir),
                is_dir: true,
            });
        }

        let conv_db = data_dir
            .join("conversations")
            .join(format!("{}.db", ctx.agent_session_id));
        if conv_db.is_file() {
            out.push(StorageEntry {
                kind: StorageKind::Conversation,
                label: "Conversation DB".into(),
                path: conv_db.display().to_string(),
                bytes: agy_db_bytes(&conv_db),
                is_dir: false,
            });
        }

        out
    }

    fn legacy_tmp(&self, entries: &[StorageEntry]) -> Option<(String, u64)> {
        entries
            .iter()
            .find(|e| e.kind == StorageKind::Artifacts)
            .map(|e| (e.path.clone(), e.bytes))
    }
}

/// Storage layout for OpenAI Codex CLI (`<detect_dir>/YYYY/MM/DD/rollout-<ts>-<id>.jsonl`).
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexStorage;

impl ClientStorage for CodexStorage {
    fn measure(&self, ctx: &SessionStorageCtx<'_>) -> Vec<StorageEntry> {
        let Some(rollout) =
            crate::detect::codex_transcript_in(ctx.detect_dir, ctx.agent_session_id)
        else {
            return Vec::new();
        };
        if !rollout.is_file() {
            return Vec::new();
        }
        vec![StorageEntry {
            kind: StorageKind::Conversation,
            label: "Rollout log".into(),
            path: rollout.display().to_string(),
            bytes: file_len(&rollout),
            is_dir: false,
        }]
    }
}

/// Storage layout for OpenCode.
///
/// OpenCode stores all sessions in a single shared `opencode.db`, so reporting the whole
/// database size per session would be misleading; returns an empty list.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpencodeStorage;

impl ClientStorage for OpencodeStorage {
    fn measure(&self, _ctx: &SessionStorageCtx<'_>) -> Vec<StorageEntry> {
        Vec::new()
    }
}

/// Fallback storage layout for generic/shell sessions (no client-managed store).
#[derive(Debug, Clone, Copy, Default)]
pub struct GenericStorage;

impl ClientStorage for GenericStorage {
    fn measure(&self, _ctx: &SessionStorageCtx<'_>) -> Vec<StorageEntry> {
        Vec::new()
    }
}

/// Measures client-specific storage entries for `kind` using `ctx`.
///
/// Returns an empty vector when `ctx.agent_session_id` is empty or the backend exposes no
/// per-session storage layout.
pub fn measure(kind: AgentKind, ctx: &SessionStorageCtx<'_>) -> Vec<StorageEntry> {
    if ctx.agent_session_id.is_empty() {
        return Vec::new();
    }
    crate::backend::backend(kind)
        .storage()
        .map_or_else(Vec::new, |s| s.measure(ctx))
}

/// Returns the `(path, bytes)` pair for legacy `SessionInfo::tmp_dir` / `tmp_bytes`.
pub fn legacy_tmp(kind: AgentKind, entries: &[StorageEntry]) -> Option<(String, u64)> {
    crate::backend::backend(kind)
        .storage()
        .and_then(|s| s.legacy_tmp(entries))
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn agy_db_bytes(db: &Path) -> u64 {
    let wal = PathBuf::from(format!("{}-wal", db.display()));
    let shm = PathBuf::from(format!("{}-shm", db.display()));
    file_len(db) + file_len(&wal) + file_len(&shm)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pa-storage-{tag}-{}-{}",
            std::process::id(),
            crate::time::unix_now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    #[test]
    fn empty_session_id_returns_empty_for_all_kinds() {
        let ctx = SessionStorageCtx {
            cwd: "/tmp/proj",
            agent_session_id: "",
            detect_dir: "",
            detect_db: "",
        };
        for kind in [
            AgentKind::Claude,
            AgentKind::Agy,
            AgentKind::Codex,
            AgentKind::Opencode,
            AgentKind::Generic,
        ] {
            assert!(measure(kind, &ctx).is_empty());
        }
    }

    #[test]
    fn agy_measures_full_brain_and_conversation_db_with_sidecars() {
        let root = temp_root("agy");
        let db_summary = root.join("conversation_summaries.db");
        let sid = "agy-sess-1";
        let brain = root.join("brain").join(sid);
        std::fs::create_dir_all(brain.join(".system_generated/logs")).expect("sys dir");
        std::fs::create_dir_all(brain.join("scratch")).expect("scratch dir");
        std::fs::write(brain.join("plan.md"), vec![b'a'; 120]).expect("plan");
        std::fs::write(
            brain.join(".system_generated/logs/transcript.jsonl"),
            vec![b'b'; 340],
        )
        .expect("transcript");
        std::fs::write(brain.join("scratch/tmp.txt"), vec![b'c'; 40]).expect("scratch");

        let conv_dir = root.join("conversations");
        std::fs::create_dir_all(&conv_dir).expect("conv dir");
        let conv_db = conv_dir.join(format!("{sid}.db"));
        std::fs::write(&conv_db, vec![b'd'; 500]).expect("conv db");
        std::fs::write(format!("{}-wal", conv_db.display()), vec![b'e'; 75]).expect("wal");
        std::fs::write(format!("{}-shm", conv_db.display()), vec![b'f'; 25]).expect("shm");

        let db_str = db_summary.to_string_lossy();
        let ctx = SessionStorageCtx {
            cwd: "/tmp/proj",
            agent_session_id: sid,
            detect_dir: "",
            detect_db: &db_str,
        };
        let entries = measure(AgentKind::Agy, &ctx);
        assert_eq!(entries.len(), 2);

        assert_eq!(entries[0].kind, StorageKind::Artifacts);
        assert_eq!(entries[0].label, "Brain & artifacts");
        assert_eq!(entries[0].bytes, 120 + 340 + 40);
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].path, brain.display().to_string());

        assert_eq!(entries[1].kind, StorageKind::Conversation);
        assert_eq!(entries[1].label, "Conversation DB");
        assert_eq!(entries[1].bytes, 500 + 75 + 25);
        assert!(!entries[1].is_dir);
        assert_eq!(entries[1].path, conv_db.display().to_string());

        assert_eq!(
            legacy_tmp(AgentKind::Agy, &entries),
            Some((brain.display().to_string(), 500))
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_measures_transcript_and_subagents_and_omits_missing_tmp() {
        let root = temp_root("claude");
        let cwd = root.join("proj");
        let sid = "claude-sess-1";
        let template = root
            .join("projects/{dir_dash}")
            .to_string_lossy()
            .into_owned();
        let transcript = crate::detect::claude_transcript(&template, &cwd.to_string_lossy(), sid);
        let subagents = crate::paths::claude_subagents_dir(&transcript);
        std::fs::create_dir_all(&subagents).expect("subagents dir");
        std::fs::write(&transcript, vec![b'x'; 200]).expect("transcript");
        std::fs::write(subagents.join("agent-1.jsonl"), vec![b'y'; 80]).expect("subagent");

        let cwd_str = cwd.to_string_lossy();
        let ctx = SessionStorageCtx {
            cwd: &cwd_str,
            agent_session_id: sid,
            detect_dir: &template,
            detect_db: "",
        };
        let entries = measure(AgentKind::Claude, &ctx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, StorageKind::Conversation);
        assert_eq!(entries[0].label, "Transcript & subagents");
        assert_eq!(entries[0].bytes, 280);
        assert!(!entries[0].is_dir);
        assert_eq!(legacy_tmp(AgentKind::Claude, &entries), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_measures_rollout_file_under_detect_dir() {
        let root = temp_root("codex");
        let sid = "codex-sess-42";
        let day_dir = root.join("2026/12/18");
        std::fs::create_dir_all(&day_dir).expect("day dir");
        let rollout = day_dir.join(format!("rollout-2026-12-18T10-00-00-{sid}.jsonl"));
        let line =
            format!(r#"{{"type":"session_meta","payload":{{"id":"{sid}","cwd":"/tmp/proj"}}}}"#);
        std::fs::write(&rollout, line.as_bytes()).expect("rollout");

        let dir_str = root.to_string_lossy();
        let ctx = SessionStorageCtx {
            cwd: "/tmp/proj",
            agent_session_id: sid,
            detect_dir: &dir_str,
            detect_db: "",
        };
        let entries = measure(AgentKind::Codex, &ctx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, StorageKind::Conversation);
        assert_eq!(entries[0].label, "Rollout log");
        assert_eq!(entries[0].bytes, line.len() as u64);
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].path, rollout.display().to_string());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn opencode_and_generic_return_empty() {
        let ctx = SessionStorageCtx {
            cwd: "/tmp/proj",
            agent_session_id: "sid-1",
            detect_dir: "",
            detect_db: "",
        };
        assert!(measure(AgentKind::Opencode, &ctx).is_empty());
        assert!(measure(AgentKind::Generic, &ctx).is_empty());
        let synthetic = [StorageEntry {
            kind: StorageKind::Temp,
            label: "tmp".into(),
            path: "/tmp/x".into(),
            bytes: 12,
            is_dir: true,
        }];
        assert_eq!(legacy_tmp(AgentKind::Opencode, &synthetic), None);
        assert_eq!(legacy_tmp(AgentKind::Generic, &synthetic), None);
    }
}
