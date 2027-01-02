//! Static zero-allocation facade consolidating per-agent backend logic behind sub-traits.
//!
//! Each [`AgentKind`] maps exhaustively via [`backend`] to a zero-sized static
//! [`AgentBackend`] implementation exposing only the sub-traits that agent family supports
//! ([`CliAdapter`], [`ConversationStore`], [`MoveBundle`], [`TranscriptAdapter`],
//! [`HeadlessProtocol`], [`HookAdapter`]). Adding a new coding agent adds one module here
//! and one arm in [`backend`] and [`store_for_detect`].

pub mod hooks;

mod acp;
mod agy;
mod claude;
mod codex;
mod generic;
mod opencode;

pub use hooks::{
    all_hook_adapters, hook_adapter_for, HookAsker, HookConfigFormat, HookExitPolicy, HookSignal,
    ParsedHook,
};

use crate::activity::{Activity, Subagent};
use crate::agent::{AgentCaps, AgentKind, PromptArg};
use crate::detect::{AgentSession, Marker, TitlesAndTurns};
use crate::feed::Feed;
use crate::pipeline::StepResult;
use crate::profiles::{DetectKind, Profile};
use crate::storage::ClientStorage;
use crate::store::Assignment;
use anyhow::Result;
use std::path::{Path, PathBuf};

/// Signals parsed from NDJSON lines emitted by a headless `stream-json` session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadlessEvent {
    Init(String),
    TurnStart,
    TurnEnd(String),
    /// `can_use_tool`: the request id, the tool's name, and the proposed tool input.
    Ask {
        request_id: String,
        tool_name: String,
        input: serde_json::Value,
    },
    /// `control_cancel_request`: the CLI withdrew that question.
    Cancel(String),
    /// `control_response`: the reply to our control request of that id.
    Reply(String, Result<serde_json::Value, String>),
}

/// Unified backend facade for a single [`AgentKind`].
pub trait AgentBackend: Sync {
    fn kind(&self) -> AgentKind;
    fn caps(&self) -> &'static AgentCaps;
    fn cli(&self) -> &'static dyn CliAdapter;
    fn store(&self) -> Option<&'static dyn ConversationStore> {
        None
    }
    fn transcript(&self) -> Option<&'static dyn TranscriptAdapter> {
        None
    }
    /// On-disk session storage measurer for the inspector Resources tab.
    fn storage(&self) -> Option<&'static dyn ClientStorage> {
        self.transcript().map(TranscriptAdapter::storage)
    }
    fn headless(&self) -> Option<&'static dyn HeadlessProtocol> {
        None
    }
    fn hooks(&self) -> Option<&'static dyn HookAdapter> {
        None
    }

    /// Reads the cached node-local model and custom-agent catalog without spawning subprocesses.
    fn catalog(
        &self,
        _home: &Path,
        _workdir: Option<&Path>,
    ) -> Option<protoagent_protocol::AgentCatalog> {
        None
    }

    /// Whether the backend's on-disk model catalog cache under `home` is missing or stale.
    fn catalog_stale(&self, _home: &Path) -> bool {
        false
    }

    /// Refreshes the backend's on-disk model catalog cache under `home` (may spawn the CLI via
    /// `protoagent_sys::spawn_own` / `output`).
    fn refresh_catalog(&self, _home: &Path) -> Result<()> {
        Ok(())
    }

    /// Generates a short session summary from `prompt` and `transcript`.
    fn summarize(&self, prompt: &str, _transcript: &Path) -> Result<String> {
        crate::summary::summarize_default(prompt)
    }

    /// Returns an offline locally stored summary fallback for `transcript`, if supported.
    fn summary_fallback(&self, _transcript: &Path) -> Option<String> {
        None
    }
}

/// CLI argument formatting, environment overrides, and session-id validation for an agent.
pub trait CliAdapter: Sync {
    /// Quoted tail of the agent command for `sh -c`; `fresh` is a start from scratch.
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String;

    /// Extra environment variables inserted when launching a headless session.
    fn headless_env(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// Rejects session ids that the agent CLI would misinterpret (e.g. leading `-`).
    fn validate_session_id(&self, _session_id: &str) -> Result<()> {
        Ok(())
    }

    /// CLI flags for an interactive headless session over NDJSON pipes.
    fn headless_interactive_args(&self) -> &'static [&'static str] {
        &[]
    }

    /// CLI arguments to override the model for a single pipeline step.
    fn model_args(&self, _model: &str) -> Vec<String> {
        Vec::new()
    }
}

/// On-disk conversation store discovery, listing, deletion, and metadata lookup.
pub trait ConversationStore: Sync {
    fn session_exists(&self, profile: &Profile, workdir: &str, session_id: &str) -> bool;
    fn snapshot(&self, profile: &Profile, workdir: &str) -> Marker;
    fn probe(&self, profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>>;
    fn list_sessions(&self, profile: &Profile, workdir: &str) -> Vec<AgentSession>;
    fn delete_session(&self, profile: &Profile, workdir: &str, id: &str) -> Result<()>;
    fn session_titles(&self, profile: &Profile, sessions: &[(&str, &str)])
        -> Vec<(String, String)>;
    fn session_turns(&self, profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, u32)>;

    /// Fetches titles and user turn counts together (overridden when one scan reads both).
    fn session_titles_and_turns(
        &self,
        profile: &Profile,
        sessions: &[(&str, &str)],
    ) -> TitlesAndTurns {
        (
            self.session_titles(profile, sessions),
            self.session_turns(profile, sessions),
        )
    }

    /// Resolves the transcript path from raw `detect.dir` / `detect.db` settings when no full
    /// [`Profile`] is available (e.g. daemon watchdog or fallback assignment lookup).
    fn transcript_path_for_detect(
        &self,
        detect_dir: &str,
        detect_db: &str,
        cwd: &str,
        session_id: &str,
    ) -> Option<PathBuf>;

    fn transcript_path(&self, profile: &Profile, cwd: &str, session_id: &str) -> Option<PathBuf> {
        self.transcript_path_for_detect(&profile.detect.dir, &profile.detect.db, cwd, session_id)
    }

    /// Cross-node conversation bundle export/import, if this store supports moving sessions.
    fn move_bundle(&self) -> Option<&'static dyn MoveBundle> {
        None
    }

    /// Whether this store can identify a running process's active session id from its PID
    /// (for example via open conversation files under `/proc/<pid>/fd`).
    fn supports_pid_session_id(&self) -> bool {
        false
    }

    /// Returns the active session id owned by running process `pid` for the store configured
    /// by `detect_db`, if determinable.
    fn session_id_for_pid(&self, _pid: i32, _detect_db: &str) -> Option<String> {
        None
    }
}

/// Agent-agnostic bundle packing/unpacking for cross-node session moves.
pub trait MoveBundle: Sync {
    /// Whether `profile` uses a conversation store layout this bundle can pack and unpack.
    fn supports_profile(&self, profile: &Profile) -> bool;
    /// Verifies that the source conversation files exist on disk before starting a move.
    fn verify_source(&self, profile: &Profile, cwd: &str, sid: &str) -> Result<()>;
    /// Total byte size of the conversation files to move.
    fn byte_size(&self, profile: &Profile, cwd: &str, sid: &str) -> u64;
    /// Copies the conversation payload into `out_dir`.
    fn export(&self, profile: &Profile, cwd: &str, sid: &str, out_dir: &Path) -> Result<()>;
    /// Ensures `sid` does not already exist in the target store before import.
    fn ensure_target_absent(&self, profile: &Profile, cwd: &str, sid: &str) -> Result<()>;
    /// Restores the conversation payload from `from_dir` into the target store.
    fn import(&self, profile: &Profile, cwd: &str, sid: &str, from_dir: &Path) -> Result<()>;
}

/// The inputs of a cached [`Activity`]: it is current while none of them changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityInputs {
    /// Compared by `(mtime, size)`; the main transcript comes first.
    pub files: Vec<PathBuf>,
    /// `(title, running)` of each subagent, for a backend that keeps them outside `files`.
    pub subagents: Vec<(String, bool)>,
}

/// Transcript parsing, activity feed, subagent listing, and disk-storage measurement.
pub trait TranscriptAdapter: Sync {
    fn read_activity(&self, data: &str) -> Activity;
    fn subagents(&self, path: &Path) -> Vec<Subagent>;

    /// Creates a fresh incremental artifact parser for this agent's transcript format.
    fn new_artifact_parser(&self) -> Box<dyn crate::extract::TranscriptParser>;

    /// Creates a fresh incremental activity scanner for this agent's transcript format.
    fn new_activity_scanner(&self) -> Box<dyn crate::activity::ActivityScanner>;

    /// Legacy [`crate::extract::TranscriptFormat`] matching this adapter.
    fn format(&self) -> crate::extract::TranscriptFormat;

    /// Files whose `(mtime, size)` changes invalidate cached extracted artifacts for `path`.
    fn artifact_watch_files(&self, path: &Path) -> Vec<PathBuf> {
        vec![path.to_path_buf()]
    }

    /// Subagent transcript files scanned incrementally alongside the main transcript at `path`.
    fn subagent_artifact_files(&self, _path: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Sidecar files (e.g. brain Markdown/images) surfaced directly as file artifacts for `path`.
    fn extra_artifact_files(&self, _path: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    /// What invalidates the cached [`Activity`] for `path`.
    fn activity_inputs(&self, path: &Path) -> ActivityInputs {
        ActivityInputs {
            files: vec![path.to_path_buf()],
            ..Default::default()
        }
    }

    /// Returns `(total, active)` subagent counts, or `None` if this backend does not
    /// track subagent counts for the watchdog. `active_within` is the recency window for a backend
    /// that knows activity only by file writes (Claude); `agy` records the state itself.
    fn subagent_counts(
        &self,
        _transcript: &Path,
        _detect_db: &str,
        _session_id: &str,
        _active_within: std::time::Duration,
    ) -> Option<(u64, u64)> {
        None
    }

    fn storage(&self) -> &'static dyn ClientStorage;
}

/// NDJSON dialect parser and formatter for headless (`stream-json`) sessions.
pub trait HeadlessProtocol: Sync {
    fn parse_event(&self, line: &str, capture_init: bool) -> Option<HeadlessEvent> {
        let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        self.parse_event_value(&v, capture_init)
    }

    /// Parses a pre-parsed NDJSON event value (avoids double JSON parsing when also feeding a
    /// [`Feed`]).
    fn parse_event_value(&self, v: &serde_json::Value, capture_init: bool)
        -> Option<HeadlessEvent>;

    fn apply_feed_line(&self, feed: &mut Feed, line: &str) {
        let Ok(ev) = serde_json::from_str::<serde_json::Value>(line) else {
            return;
        };
        self.apply_feed_value(feed, &ev, line);
    }

    /// Folds a pre-parsed NDJSON event value into `feed`.
    fn apply_feed_value(&self, feed: &mut Feed, ev: &serde_json::Value, line: &str);
    fn parse_step_result(&self, line: &str) -> Option<StepResult>;
    fn user_message_with_images(&self, text: &str, images: &[(String, String)]) -> String;

    /// Translates a semantic [`protoagent_protocol::PermissionDecision`] into this agent's
    /// native stdin reply JSON, or `None` if this backend does not support permission replies.
    fn encode_permission(
        &self,
        _decision: &protoagent_protocol::PermissionDecision,
    ) -> Option<serde_json::Value> {
        None
    }

    /// Translates a semantic [`protoagent_protocol::SessionControl`] into this agent's native
    /// stdin control request JSON, or `None` if this backend does not support live controls.
    fn encode_control(
        &self,
        _control: &protoagent_protocol::SessionControl,
    ) -> Option<serde_json::Value> {
        None
    }
}

/// Per-agent PTY hook adapter: optional CLI placeholder expansion, config metadata/rendering,
/// event allowlist, and fail-safe redacted payload parsing.
pub trait HookAdapter: Sync {
    /// Canonical lowercase agent identifier (e.g. `"claude"`, `"gemini"`, `"codex"`).
    fn agent_name(&self) -> &'static str;
    /// Optional command template placeholder (e.g. `"{hooks}"`, `"{codex_hooks}"`).
    fn placeholder(&self) -> &'static str {
        ""
    }
    /// Expanded CLI arguments for [`Self::placeholder`] (empty when no CLI injection exists).
    fn expand(&self) -> String {
        String::new()
    }
    /// Configuration file format consumed by this agent's hook engine.
    fn config_format(&self) -> HookConfigFormat;
    /// Standard project/user hook configuration file paths.
    fn config_paths(&self) -> &'static [&'static str];
    /// Exit-code / failure semantics for command hooks.
    fn exit_policy(&self) -> HookExitPolicy;
    /// Whether native hook payloads carry a dedicated subagent identifier field.
    fn supports_subagent_id(&self) -> bool;
    /// Exact allowlist of hook event names supported by this adapter.
    fn events(&self) -> &'static [&'static str];
    /// Renders a fail-safe hook configuration snippet calling `hook_cmd`.
    fn render_config(&self, hook_cmd: &str) -> String;
    /// Parses one JSON object payload into a validated, redacted [`ParsedHook`].
    fn parse_payload(&self, v: &serde_json::Value) -> Option<ParsedHook>;
}

/// Returns the static backend implementation for `kind`.
pub fn backend(kind: AgentKind) -> &'static dyn AgentBackend {
    match kind {
        AgentKind::Claude => &claude::BACKEND,
        AgentKind::Agy => &agy::BACKEND,
        AgentKind::Codex => &codex::BACKEND,
        AgentKind::Opencode => &opencode::BACKEND,
        AgentKind::Acp => &acp::BACKEND,
        AgentKind::Generic => &generic::BACKEND,
    }
}

/// All registered agent backends (used for hook placeholder expansion and dialect fallback).
pub fn all_backends() -> &'static [&'static dyn AgentBackend] {
    static ALL: [&dyn AgentBackend; 6] = [
        &claude::BACKEND,
        &agy::BACKEND,
        &codex::BACKEND,
        &opencode::BACKEND,
        &acp::BACKEND,
        &generic::BACKEND,
    ];
    &ALL
}

/// Reads cached node-local catalogs across all registered backends without spawning subprocesses.
pub fn agent_catalogs(
    home: &Path,
    workdir: Option<&Path>,
) -> Vec<protoagent_protocol::AgentCatalog> {
    all_backends()
        .iter()
        .filter_map(|b| b.catalog(home, workdir))
        .collect()
}

/// Returns the conversation store backend matching a profile's [`DetectKind`].
pub fn store_for_detect(kind: DetectKind) -> Option<&'static dyn ConversationStore> {
    match kind {
        DetectKind::FileGlob => claude::BACKEND.store(),
        DetectKind::Agy => agy::BACKEND.store(),
        DetectKind::Codex => codex::BACKEND.store(),
        DetectKind::Sqlite => opencode::BACKEND.store(),
        DetectKind::None => None,
    }
}

/// Shared `sh -c` suffix formatter for CLI adapters.
pub(crate) fn format_default_cmd_suffix(
    kind: AgentKind,
    assignment: &Assignment,
    fresh: bool,
    map_prompt_flag: impl FnOnce(&'static str, &[String]) -> &'static str,
) -> String {
    let mut out = String::new();
    let prompt_arg = AgentKind::prompt_arg_for_kind(kind, &assignment.agent);
    let has_prompt = fresh && !assignment.prompt.trim().is_empty();
    if has_prompt {
        match prompt_arg {
            PromptArg::Positional => {
                out.push(' ');
                out.push_str(&crate::budgets::shell_quote(&assignment.prompt));
            }
            PromptArg::Flag(flag) => {
                let flag = map_prompt_flag(flag, &assignment.args);
                out.push(' ');
                out.push_str(flag);
                out.push(' ');
                out.push_str(&crate::budgets::shell_quote(&assignment.prompt));
            }
            PromptArg::None | PromptArg::Trailing => {}
        }
    }
    let drop_effort = if kind.caps().supports_effort {
        let mut model = None;
        let mut args_it = assignment.args.iter();
        while let Some(a) = args_it.next() {
            if a == "--model" {
                model = args_it.next().map(String::as_str);
            } else if let Some(val) = a.strip_prefix("--model=") {
                model = Some(val);
            }
        }
        !kind.model_supports_effort(model.unwrap_or(""))
    } else {
        false
    };
    let mut it = assignment.args.iter();
    while let Some(a) = it.next() {
        if drop_effort {
            if a == "--effort" {
                let _ = it.next();
                continue;
            }
            if a.starts_with("--effort=") {
                continue;
            }
        }
        out.push(' ');
        out.push_str(&crate::budgets::shell_quote(a));
    }
    if has_prompt && prompt_arg == PromptArg::Trailing {
        out.push_str(" -- ");
        out.push_str(&crate::budgets::shell_quote(&assignment.prompt));
    }
    out
}

/// Parses a canonical `protoagent_acp_v1` `turn_end` event line into a [`StepResult`].
pub(super) fn parse_canonical_step_result(line: &str) -> Option<StepResult> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let env: protoagent_protocol::events::CanonicalEnvelope = serde_json::from_str(trimmed).ok()?;
    if env.proto != "acp" {
        return None;
    }
    match env.event {
        protoagent_protocol::events::CanonicalEvent::TurnEnd {
            stop_reason,
            error,
            error_kind,
            usage,
        } => {
            let is_error = error.is_some()
                || error_kind.is_some()
                || matches!(
                    stop_reason.as_str(),
                    "error"
                        | "auth_required"
                        | "mcp_unsupported"
                        | "loop_aborted"
                        | "budget_exceeded"
                );
            Some(StepResult {
                subtype: stop_reason,
                is_error,
                cost_usd: usage.and_then(|u| u.cost_usd).unwrap_or(0.0),
                turns: 1,
                secs: 0,
                denials: 0,
            })
        }
        _ => None,
    }
}

/// Returns sorted regular files under `dir`, recursively (skipping symlinks).
pub(crate) fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            out.extend(walk_files(&p));
        } else if ft.is_file() {
            out.push(p);
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_returns_expected_sub_traits_for_all_kinds() {
        let claude = backend(AgentKind::Claude);
        assert_eq!(claude.kind(), AgentKind::Claude);
        assert_eq!(claude.caps(), AgentKind::Claude.caps());
        assert!(claude.store().is_some());
        assert!(claude.store().unwrap().move_bundle().is_some());
        assert!(claude.transcript().is_some());
        assert!(claude.headless().is_some());
        assert!(claude.hooks().is_some());
        assert_eq!(claude.cli().headless_env().len(), 2);

        let agy = backend(AgentKind::Agy);
        assert_eq!(agy.kind(), AgentKind::Agy);
        assert_eq!(agy.caps(), AgentKind::Agy.caps());
        assert!(agy.store().is_some());
        assert!(agy.store().unwrap().move_bundle().is_some());
        assert!(agy.transcript().is_some());
        assert!(agy.headless().is_some());
        assert!(agy.hooks().is_none());

        let codex = backend(AgentKind::Codex);
        assert_eq!(codex.kind(), AgentKind::Codex);
        assert_eq!(codex.caps(), AgentKind::Codex.caps());
        assert!(codex.store().is_some());
        assert!(codex.store().unwrap().move_bundle().is_none());
        assert!(codex.transcript().is_some());
        assert!(codex.headless().is_some());
        assert!(codex.hooks().is_some());
        assert!(codex.cli().validate_session_id("--last").is_err());
        assert!(codex.cli().validate_session_id("bad\nid").is_err());

        let opencode = backend(AgentKind::Opencode);
        assert_eq!(opencode.kind(), AgentKind::Opencode);
        assert_eq!(opencode.caps(), AgentKind::Opencode.caps());
        assert!(opencode.store().is_some());
        assert!(opencode.store().unwrap().move_bundle().is_none());
        assert!(opencode.transcript().is_none());
        assert!(opencode.headless().is_none());
        assert!(opencode.hooks().is_none());

        let generic = backend(AgentKind::Generic);
        assert_eq!(generic.kind(), AgentKind::Generic);
        assert_eq!(generic.caps(), AgentKind::Generic.caps());
        assert!(generic.store().is_none());
        assert!(generic.transcript().is_none());
        assert!(generic.headless().is_none());
        assert!(generic.hooks().is_none());
    }

    #[test]
    fn headless_protocols_dispatch_strictly_by_backend() {
        let claude_hp = backend(AgentKind::Claude).headless().unwrap();
        let agy_hp = backend(AgentKind::Agy).headless().unwrap();

        let agy_init = r#"{"event":"init","conversation_id":"conv-1"}"#;
        let claude_init = r#"{"type":"system","subtype":"init","session_id":"sid-1"}"#;

        assert_eq!(
            claude_hp.parse_event(claude_init, true),
            Some(HeadlessEvent::Init("sid-1".into()))
        );
        assert_eq!(claude_hp.parse_event(agy_init, true), None);

        assert_eq!(
            agy_hp.parse_event(agy_init, true),
            Some(HeadlessEvent::Init("conv-1".into()))
        );
        assert_eq!(agy_hp.parse_event(claude_init, true), None);

        let mut claude_feed = Feed::default();
        claude_feed.apply_for(
            AgentKind::Claude,
            r#"{"event":"user","message":{"content":"wrong dialect"}}"#,
        );
        assert!(claude_feed.items.is_empty());

        let mut agy_feed = Feed::default();
        agy_feed.apply_for(
            AgentKind::Agy,
            r#"{"type":"user","message":{"content":"wrong dialect"}}"#,
        );
        assert!(agy_feed.items.is_empty());
    }

    #[test]
    fn step_result_parses_strictly_by_backend() {
        let claude_hp = backend(AgentKind::Claude).headless().unwrap();
        let agy_hp = backend(AgentKind::Agy).headless().unwrap();

        let claude_line = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.25,"num_turns":3,"duration_ms":4200,"permission_denials":[]}"#;
        let agy_line = r#"{"event":"result","result":{"status":"ERROR","finished_reason":"max_turns","num_turns":5,"duration_seconds":9.4,"denials":["bash"]}}"#;

        let cr = claude_hp.parse_step_result(claude_line).unwrap();
        assert_eq!(cr.subtype, "success");
        assert_eq!(cr.turns, 3);
        assert!(claude_hp.parse_step_result(agy_line).is_none());

        let ar = agy_hp.parse_step_result(agy_line).unwrap();
        assert!(ar.is_error);
        assert_eq!(ar.subtype, "max_turns");
        assert_eq!(ar.turns, 5);
        assert_eq!(ar.secs, 9);
        assert_eq!(ar.denials, 1);
        assert!(agy_hp.parse_step_result(claude_line).is_none());
    }

    #[test]
    fn hook_adapters_expand_placeholders_via_profiles() {
        let claude_profile = Profile::builtin("claude").unwrap();
        assert!(claude_profile.launch_cmd("abc").contains("--settings "));

        let codex_profile = Profile::builtin("codex").unwrap();
        let codex_cmd = codex_profile.launch_cmd("abc");
        assert!(codex_cmd.contains("notify="));
        assert!(codex_cmd.contains("osc9"));

        let generic = Profile::builtin("shell").unwrap();
        assert_eq!(generic.launch_cmd("abc"), generic.launch);
    }

    #[test]
    fn agy_headless_parses_step_update_and_result_events() {
        let agy_hp = backend(AgentKind::Agy).headless().unwrap();

        for line in [
            r#"{"event":"step_update","step_update":{"step_index":0,"state":"DONE","step_type":"user_input"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"parameters":{"Path":"/w/lib.rs"}}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"Working"}}"#,
        ] {
            assert_eq!(
                agy_hp.parse_event(line, false),
                Some(HeadlessEvent::TurnStart),
                "expected TurnStart for {line}"
            );
        }

        let res = r#"{"event":"result","result":{"status":"SUCCESS","response":"Done."}}"#;
        assert_eq!(
            agy_hp.parse_event(res, false),
            Some(HeadlessEvent::TurnEnd("Done.".into()))
        );
    }

    #[test]
    fn store_for_detect_maps_all_detect_kinds() {
        assert!(store_for_detect(DetectKind::FileGlob).is_some());
        assert!(store_for_detect(DetectKind::Agy).is_some());
        assert!(store_for_detect(DetectKind::Codex).is_some());
        assert!(store_for_detect(DetectKind::Sqlite).is_some());
        assert!(store_for_detect(DetectKind::None).is_none());
    }

    #[test]
    fn backend_storage_matches_transcript_support() {
        assert!(backend(AgentKind::Claude).storage().is_some());
        assert!(backend(AgentKind::Agy).storage().is_some());
        assert!(backend(AgentKind::Codex).storage().is_some());
        assert!(backend(AgentKind::Opencode).storage().is_none());
        assert!(backend(AgentKind::Generic).storage().is_none());
    }

    #[test]
    fn backend_transcript_path_for_detect_dispatches_per_agent() {
        let dir = std::env::temp_dir().join(format!(
            "pa-backend-detect-{}-{}",
            std::process::id(),
            crate::time::unix_now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let day = dir.join("2026/12/26");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join("rollout-2026-12-26-codex-b1.jsonl");
        std::fs::write(
            &rollout,
            r#"{"type":"session_meta","payload":{"id":"codex-b1","cwd":"/repo"}}"#,
        )
        .unwrap();

        let claude_path = backend(AgentKind::Claude)
            .store()
            .unwrap()
            .transcript_path_for_detect("/cfg/{dir_dash}", "", "/repo", "sid-c1")
            .unwrap();
        assert_eq!(
            claude_path,
            crate::detect::claude_transcript("/cfg/{dir_dash}", "/repo", "sid-c1")
        );

        let agy_db = dir.join("conversation_summaries.db");
        let agy_path = backend(AgentKind::Agy)
            .store()
            .unwrap()
            .transcript_path_for_detect("", &agy_db.to_string_lossy(), "/repo", "sid-a1")
            .unwrap();
        assert_eq!(
            agy_path,
            dir.join("brain/sid-a1/.system_generated/logs/transcript.jsonl")
        );

        let codex_path = backend(AgentKind::Codex)
            .store()
            .unwrap()
            .transcript_path_for_detect(&dir.to_string_lossy(), "", "/repo", "codex-b1");
        assert_eq!(codex_path, Some(rollout));

        assert_eq!(
            backend(AgentKind::Opencode)
                .store()
                .unwrap()
                .transcript_path_for_detect("", "", "/repo", "sid-o1"),
            None
        );
        assert!(backend(AgentKind::Generic).store().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backend_subagent_counts_dispatches_per_agent() {
        let dir = std::env::temp_dir().join(format!(
            "pa-backend-subagents-{}-{}",
            std::process::id(),
            crate::time::unix_now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let claude_transcript = dir.join("claude/sid.jsonl");
        let sub_dir = crate::paths::claude_subagents_dir(&claude_transcript);
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(sub_dir.join("agent-1.jsonl"), b"{}\n").unwrap();

        let counts = backend(AgentKind::Claude)
            .transcript()
            .unwrap()
            .subagent_counts(
                &claude_transcript,
                "",
                "sid",
                std::time::Duration::from_secs(10),
            );
        assert_eq!(counts, Some((1, 1)));

        let agy_db = dir.join("agy/conversation_summaries.db");
        let agy_counts = backend(AgentKind::Agy)
            .transcript()
            .unwrap()
            .subagent_counts(
                &dir.join("agy/transcript.jsonl"),
                &agy_db.to_string_lossy(),
                "sid-a",
                std::time::Duration::from_secs(10),
            );
        assert_eq!(agy_counts, Some((0, 0)));

        let codex_counts = backend(AgentKind::Codex)
            .transcript()
            .unwrap()
            .subagent_counts(
                &dir.join("rollout.jsonl"),
                "",
                "sid-x",
                std::time::Duration::from_secs(10),
            );
        assert_eq!(codex_counts, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backend_activity_scanner_and_format_dispatch_for_all_kinds() {
        use crate::extract::TranscriptFormat;

        let claude_t = backend(AgentKind::Claude).transcript().unwrap();
        assert_eq!(claude_t.format(), TranscriptFormat::Claude);
        assert_eq!(
            TranscriptFormat::from(AgentKind::Claude),
            TranscriptFormat::Claude
        );
        let mut cs = claude_t.new_activity_scanner();
        cs.feed_lines(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"Claude hi"}}"#,
        );
        let cs_clone = cs.box_clone();
        assert_eq!(cs_clone.snapshot().turns.len(), 1);
        assert_eq!(cs_clone.snapshot().turns[0].text, "Claude hi");
        // Ignores agy dialect.
        cs.feed_lines(
            r#"{"type":"USER_INPUT","created_at":"2026-01-01T00:00:01Z","content":"Agy hi"}"#,
        );
        assert_eq!(cs.snapshot().turns.len(), 1);

        let agy_t = backend(AgentKind::Agy).transcript().unwrap();
        assert_eq!(agy_t.format(), TranscriptFormat::Agy);
        assert_eq!(
            TranscriptFormat::from(AgentKind::Agy),
            TranscriptFormat::Agy
        );
        let mut ags = agy_t.new_activity_scanner();
        ags.feed_lines(
            r#"{"type":"USER_INPUT","created_at":"2026-01-01T00:00:00Z","content":"Agy hi"}"#,
        );
        let ags_clone = ags.box_clone();
        assert_eq!(ags_clone.snapshot().turns.len(), 1);
        assert_eq!(ags_clone.snapshot().turns[0].text, "Agy hi");
        // Ignores Claude dialect.
        ags.feed_lines(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01Z","message":{"content":"Claude hi"}}"#,
        );
        assert_eq!(ags.snapshot().turns.len(), 1);

        let codex_t = backend(AgentKind::Codex).transcript().unwrap();
        assert_eq!(codex_t.format(), TranscriptFormat::Codex);
        assert_eq!(
            TranscriptFormat::from(AgentKind::Codex),
            TranscriptFormat::Codex
        );
        let mut xs = codex_t.new_activity_scanner();
        xs.feed_lines(
            r#"{"timestamp":"2026-01-01T00:00:00Z","type":"event_msg","payload":{"type":"user_message","message":"Codex hi"}}"#,
        );
        let xs_clone = xs.box_clone();
        assert_eq!(xs_clone.snapshot().turns.len(), 1);
        assert_eq!(xs_clone.snapshot().turns[0].text, "Codex hi");
        // Ignores Claude dialect.
        xs.feed_lines(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01Z","message":{"content":"Claude hi"}}"#,
        );
        assert_eq!(xs.snapshot().turns.len(), 1);

        assert!(backend(AgentKind::Opencode).transcript().is_none());
        assert_eq!(
            TranscriptFormat::from(AgentKind::Opencode),
            TranscriptFormat::Claude
        );
        assert!(backend(AgentKind::Generic).transcript().is_none());
        assert_eq!(
            TranscriptFormat::from(AgentKind::Generic),
            TranscriptFormat::Claude
        );
    }

    #[test]
    fn backend_pid_session_id_support_dispatches_for_all_kinds() {
        for kind in [AgentKind::Claude, AgentKind::Codex, AgentKind::Opencode] {
            let store = backend(kind).store().unwrap();
            assert!(!store.supports_pid_session_id(), "{kind:?}");
            assert_eq!(
                store.session_id_for_pid(std::process::id() as i32, ""),
                None
            );
        }

        let agy_store = backend(AgentKind::Agy).store().unwrap();
        assert!(agy_store.supports_pid_session_id());
        let empty_dir = std::env::temp_dir().join(format!(
            "pa-backend-pid-{}-{}",
            std::process::id(),
            crate::time::unix_now()
        ));
        let _ = std::fs::remove_dir_all(&empty_dir);
        std::fs::create_dir_all(&empty_dir).unwrap();
        let fake_db = empty_dir.join("conversation_summaries.db");
        assert_eq!(
            agy_store.session_id_for_pid(0, &fake_db.to_string_lossy()),
            None
        );
        let _ = std::fs::remove_dir_all(&empty_dir);

        assert!(backend(AgentKind::Generic).store().is_none());
    }

    #[test]
    fn backend_summary_fallback_dispatches_for_all_kinds() {
        let missing =
            Path::new("/nonexistent/brain/conv-1/.system_generated/logs/transcript.jsonl");
        for kind in [
            AgentKind::Claude,
            AgentKind::Agy,
            AgentKind::Codex,
            AgentKind::Opencode,
            AgentKind::Generic,
        ] {
            assert_eq!(backend(kind).summary_fallback(missing), None, "{kind:?}");
        }

        #[cfg(feature = "sqlite")]
        {
            let root = std::env::temp_dir().join(format!(
                "pa-backend-sum-{}-{}",
                std::process::id(),
                crate::time::unix_now()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let logs = root.join("brain/conv-42/.system_generated/logs");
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
                INSERT INTO conversation_summaries VALUES ('conv-42', 'Agy title', 'preview');",
            )
            .unwrap();
            drop(conn);

            assert_eq!(
                backend(AgentKind::Agy)
                    .summary_fallback(&transcript)
                    .as_deref(),
                Some("Agy title")
            );
            for kind in [
                AgentKind::Claude,
                AgentKind::Codex,
                AgentKind::Opencode,
                AgentKind::Generic,
            ] {
                assert_eq!(
                    backend(kind).summary_fallback(&transcript),
                    None,
                    "{kind:?}"
                );
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}
