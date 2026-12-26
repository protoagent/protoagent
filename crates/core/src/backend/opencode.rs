//! OpenCode backend implementation.

use super::{format_default_cmd_suffix, AgentBackend, CliAdapter, ConversationStore};
use crate::agent::{AgentCaps, AgentKind};
use crate::detect::{self, AgentSession, Marker};
use crate::profiles::Profile;
use crate::store::Assignment;
use anyhow::Result;
use std::path::PathBuf;

pub(super) static BACKEND: OpencodeBackend = OpencodeBackend;

pub(super) struct OpencodeBackend;

impl AgentBackend for OpencodeBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Opencode
    }

    fn caps(&self) -> &'static AgentCaps {
        AgentKind::Opencode.caps()
    }

    fn cli(&self) -> &'static dyn CliAdapter {
        &OpencodeCli
    }

    fn store(&self) -> Option<&'static dyn ConversationStore> {
        Some(&OpencodeStore)
    }
}

struct OpencodeCli;

impl CliAdapter for OpencodeCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        format_default_cmd_suffix(AgentKind::Opencode, assignment, fresh, |flag, _| flag)
    }

    fn model_args(&self, model: &str) -> Vec<String> {
        let m = model.trim();
        if m.is_empty() {
            Vec::new()
        } else {
            vec!["--model".into(), m.to_string()]
        }
    }
}

struct OpencodeStore;

impl ConversationStore for OpencodeStore {
    fn session_exists(&self, profile: &Profile, _workdir: &str, session_id: &str) -> bool {
        #[cfg(feature = "sqlite")]
        {
            detect::opencode::session_exists(&profile.detect.db, session_id)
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
            detect::opencode::snapshot(&profile.detect.db, workdir)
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
            detect::opencode::probe(workdir, before)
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
            detect::opencode::list_sessions(&profile.detect.db, workdir)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = workdir;
            detect::warn_no_sqlite(profile);
            Vec::new()
        }
    }

    fn delete_session(&self, profile: &Profile, workdir: &str, id: &str) -> Result<()> {
        #[cfg(feature = "sqlite")]
        {
            detect::opencode::delete_session(&profile.detect.db, workdir, id)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = (workdir, id);
            Err(detect::no_sqlite(profile))
        }
    }

    fn session_titles(
        &self,
        profile: &Profile,
        sessions: &[(&str, &str)],
    ) -> Vec<(String, String)> {
        #[cfg(feature = "sqlite")]
        {
            detect::opencode::session_titles(&profile.detect.db, sessions)
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = sessions;
            detect::warn_no_sqlite(profile);
            Vec::new()
        }
    }

    fn session_turns(&self, _profile: &Profile, _sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
        Vec::new()
    }

    fn transcript_path_for_detect(
        &self,
        _detect_dir: &str,
        _detect_db: &str,
        _cwd: &str,
        _session_id: &str,
    ) -> Option<PathBuf> {
        None
    }
}
