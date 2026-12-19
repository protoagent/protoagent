//! OpenAI Codex CLI backend implementation.

use super::{
    format_default_cmd_suffix, AgentBackend, CliAdapter, ConversationStore, HookAdapter,
    TranscriptAdapter,
};
use crate::activity::{self, Activity, Subagent};
use crate::agent::{AgentCaps, AgentKind};
use crate::detect::{self, AgentSession, Marker, TitlesAndTurns};
use crate::extract::TranscriptFormat;
use crate::profiles::Profile;
use crate::storage::{ClientStorage, CodexStorage};
use crate::store::Assignment;
use anyhow::Result;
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

    fn hooks(&self) -> Option<&'static dyn HookAdapter> {
        Some(&CodexHooks)
    }
}

struct CodexCli;

impl CliAdapter for CodexCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        format_default_cmd_suffix(AgentKind::Codex, assignment, fresh, |flag, _| flag)
    }

    fn validate_session_id(&self, session_id: &str) -> Result<()> {
        // `codex resume <id>`: an id like `--last` would be read as a flag.
        anyhow::ensure!(
            !session_id.starts_with('-'),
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

    fn transcript_path(&self, profile: &Profile, _cwd: &str, session_id: &str) -> Option<PathBuf> {
        detect::codex_transcript(profile, session_id)
    }
}

struct CodexTranscript;

impl TranscriptAdapter for CodexTranscript {
    fn format(&self) -> TranscriptFormat {
        TranscriptFormat::Codex
    }

    fn read_activity(&self, data: &str) -> Activity {
        activity::codex::read(data)
    }

    fn subagents(&self, _path: &Path) -> Vec<Subagent> {
        Vec::new()
    }

    fn storage(&self) -> &'static dyn ClientStorage {
        &CodexStorage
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
