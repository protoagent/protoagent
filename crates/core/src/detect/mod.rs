//! Session id detection, conversation history and live-process scanning across agent backends.
//!
//! Dispatches on [`DetectKind`]: Claude (`claude.rs`), OpenCode (`opencode.rs`), Antigravity CLI
//! (`agy.rs`), OpenAI Codex CLI (`codex.rs`), and process-table liveness (`live.rs`).

pub(crate) mod agy;
pub(crate) mod claude;
pub(crate) mod codex;
mod live;
#[cfg(feature = "sqlite")]
pub(crate) mod opencode;

use anyhow::Result;
use std::path::PathBuf;

use crate::profiles::{DetectKind, Profile};

pub(crate) use agy::strip_agy_env;
pub use agy::{
    agy_custom_agents, agy_data_dir_from_db, agy_export_summary, agy_import_summary,
    agy_models_stale, agy_session_id_for_pid, agy_snapshot_db, agy_subagent_counts, agy_subagents,
    agy_summary_text, load_cached_agy_models, parse_agy_models, refresh_agy_models, AgyModel,
    AgySubagent,
};
pub use claude::{claude_dir, claude_transcript};
pub(crate) use codex::clean_prompt;
pub use codex::{codex_transcript, codex_transcript_in};
pub use live::live_sessions;

/// Snapshot of the agent's store before launch — used to find the NEW session id.
#[derive(Debug, Clone, Default)]
pub enum Marker {
    Claude {
        path: String,
        time: i64,
        /// Entries that existed before launch (other live sessions also update mtime).
        known: Vec<String>,
    },
    Agy {
        db_path: String,
        time: i64,
        known: Vec<String>,
    },
    Codex {
        path: String,
        time: i64,
        known: Vec<String>,
    },
    Sqlite {
        db_path: String,
        time: i64,
    },
    #[default]
    None,
}

impl Marker {
    /// Records a session id already claimed by another concurrent session so discovery skips it.
    pub fn push_known(&mut self, id: String) {
        match self {
            Self::Claude { known, .. } | Self::Agy { known, .. } | Self::Codex { known, .. } => {
                known.push(id)
            }
            Self::Sqlite { .. } | Self::None => {}
        }
    }

    /// Store path captured by this marker, if any (for debug logging).
    fn path(&self) -> &str {
        match self {
            Self::Claude { path, .. } | Self::Codex { path, .. } => path,
            Self::Agy { db_path, .. } | Self::Sqlite { db_path, .. } => db_path,
            Self::None => "",
        }
    }
}

/// Agent conversation found in its store (not necessarily ours).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentSession {
    pub id: String,
    pub title: String,
    /// unix seconds of last activity
    pub updated: i64,
    /// number of user turns/requests in the conversation (0 if unknown)
    pub turns: u32,
    /// conversation is open in a live process — cannot open a second copy (Fork only)
    pub busy: bool,
    /// where it is open: "Warp", "VS Code", …
    pub live_in: Option<String>,
}

/// Whether the agent has a saved session with this id (whether resume is possible).
/// For a preassigned id (`claude --session-id`) there is no file until the user writes
/// something — in that case run launch, not resume.
pub fn session_exists(profile: &Profile, workdir: &str, session_id: &str) -> bool {
    crate::backend::store_for_detect(profile.detect.kind)
        .is_none_or(|store| store.session_exists(profile, workdir, session_id))
}

pub fn snapshot(profile: &Profile, workdir: &str) -> Marker {
    crate::backend::store_for_detect(profile.detect.kind)
        .map_or_else(Marker::default, |store| store.snapshot(profile, workdir))
}

/// Search for a new session id after launch. Poll with timeout.
pub fn discover(
    profile: &Profile,
    workdir: &str,
    before: &Marker,
    timeout: std::time::Duration,
) -> Result<String> {
    discover_until(profile, workdir, before, timeout, || false)
}

/// Polls for a new session id until found, `timeout` elapses, or `stop` returns true.
pub fn discover_until(
    profile: &Profile,
    workdir: &str,
    before: &Marker,
    timeout: std::time::Duration,
    mut stop: impl FnMut() -> bool,
) -> Result<String> {
    let dbg = std::env::var("PROTOAGENT_DEBUG").is_ok();
    if dbg {
        eprintln!(
            "[discover] kind={:?} marker={:?} workdir={}",
            profile.detect.kind, before, workdir
        );
    }
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if stop() {
            anyhow::bail!("discovery cancelled for {}", profile.name);
        }
        if let Some(id) = probe(profile, workdir, before)? {
            if dbg {
                eprintln!("[discover] FOUND {id}");
            }
            return Ok(id);
        }
        if dbg {
            let dir = if profile.detect.kind == DetectKind::FileGlob {
                claude::dir_for(profile, workdir)
                    .to_string_lossy()
                    .to_string()
            } else if profile.detect.kind == DetectKind::Codex {
                codex::dir_for(profile).to_string_lossy().to_string()
            } else {
                before.path().to_string()
            };
            eprintln!("[discover] miss, dir={dir}");
        }
        if std::time::Instant::now() > deadline {
            anyhow::bail!("timed out waiting for {} session id", profile.name);
        }
        // check cancellation at 100 ms steps while keeping the 500 ms probe cadence
        for _ in 0..5 {
            if stop() {
                anyhow::bail!("discovery cancelled for {}", profile.name);
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(100)));
        }
    }
}

pub fn probe(profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
    let Some(store) = crate::backend::store_for_detect(profile.detect.kind) else {
        return Ok(None);
    };
    store.probe(profile, workdir, before)
}

/// Agent conversations for `workdir`, newest first. Returns empty list on errors/schema drift.
pub fn list_sessions(profile: &Profile, workdir: &str) -> Vec<AgentSession> {
    let mut out = crate::backend::store_for_detect(profile.detect.kind)
        .map_or_else(Vec::new, |store| store.list_sessions(profile, workdir));
    let live = live_sessions();
    for s in &mut out {
        if let Some(host) = live.get(&s.id) {
            s.busy = true;
            s.live_in = Some(host.clone());
        }
    }
    // live sessions first, then newest
    out.sort_by_key(|a| std::cmp::Reverse((a.live_in.is_some(), a.updated)));
    out
}

/// Removes conversation `id` of `workdir` from the agent's store: Claude's transcript and its
/// sidecar folder (subagents, tool results); an opencode session is archived, which hides it
/// from opencode and from `list_sessions`; an agy session is removed via `agy conversations clean`.
pub fn delete_session(profile: &Profile, workdir: &str, id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty() && !id.contains(['/', '\\']) && id != "." && id != "..",
        "bad conversation id {id:?}"
    );
    let Some(store) = crate::backend::store_for_detect(profile.detect.kind) else {
        anyhow::bail!("{} keeps no conversation store", profile.name);
    };
    store.delete_session(profile, workdir, id)
}

/// Titles of the given conversations, each `(cwd, session id)`, as `(session id, title)`:
/// one stat per Claude transcript, one query for opencode/agy. Unknown or untitled ones are left out.
pub fn session_titles(profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, String)> {
    crate::backend::store_for_detect(profile.detect.kind)
        .map_or_else(Vec::new, |store| store.session_titles(profile, sessions))
}

/// User turn counts of the given conversations, each `(cwd, session id)`, as `(session id, turns)`.
/// Conversations with 0 or unknown turns are left out.
pub fn session_turns(profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
    crate::backend::store_for_detect(profile.detect.kind)
        .map_or_else(Vec::new, |store| store.session_turns(profile, sessions))
}

/// Titles `(session id, title)` and user turn counts `(session id, turns)` returned together.
pub type TitlesAndTurns = (Vec<(String, String)>, Vec<(String, u32)>);

/// Fetches both titles and user turn counts in one backend lookup where supported (Codex).
pub fn session_titles_and_turns(profile: &Profile, sessions: &[(&str, &str)]) -> TitlesAndTurns {
    crate::backend::store_for_detect(profile.detect.kind).map_or_else(Default::default, |store| {
        store.session_titles_and_turns(profile, sessions)
    })
}

#[cfg(test)]
pub(crate) fn codex_rollout_walk_count(root: &std::path::Path) -> usize {
    codex::rollout_walk_count(root)
}

/// The error for a SQLite-backed `profile` when core is built without the `sqlite` feature.
#[cfg(not(feature = "sqlite"))]
pub(crate) fn no_sqlite(profile: &Profile) -> anyhow::Error {
    anyhow::anyhow!(
        "{}: {:?} session detection needs protoagent-core's `sqlite` feature",
        profile.name,
        profile.detect.kind
    )
}

/// Prints [`no_sqlite`] to stderr once per process, for calls that return no error.
#[cfg(not(feature = "sqlite"))]
pub(crate) fn warn_no_sqlite(profile: &Profile) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| eprintln!("protoagent: {}", no_sqlite(profile)));
}

/// Transcript path of a session for `profile`, if this backend stores a readable transcript.
pub fn transcript_path(profile: &Profile, cwd: &str, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() {
        return None;
    }
    crate::backend::store_for_detect(profile.detect.kind)
        .and_then(|store| store.transcript_path(profile, cwd, session_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Discovery exits promptly when cancelled instead of waiting out the full timeout.
    #[test]
    fn discover_until_stops_when_cancelled() {
        let dir = std::env::temp_dir().join(format!("pa-discover-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut profile = Profile::builtin("claude").expect("claude profile");
        profile.detect.dir = dir.to_string_lossy().into_owned();
        let marker = snapshot(&profile, "/w");
        let t0 = std::time::Instant::now();
        let mut checks = 0u32;
        let res = discover_until(
            &profile,
            "/w",
            &marker,
            std::time::Duration::from_secs(30),
            || {
                checks += 1;
                checks >= 2
            },
        );
        assert!(res.is_err(), "cancelled discovery returns an error");
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "cancelled promptly, elapsed {:?}",
            t0.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
