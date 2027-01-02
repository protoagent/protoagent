use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

/// protoagent home: `PROTOAGENT_HOME` or `~/.protoagent` (resolved in `protocol::client::home`,
/// which the client side needs without core). Binaries call it once at startup.
pub fn home() -> PathBuf {
    protoagent_protocol::client::home()
}

pub fn daemon_sock(home: &Path) -> PathBuf {
    protoagent_protocol::client::sock_in(home)
}

pub fn sessions_file(home: &Path) -> PathBuf {
    home.join("sessions.json")
}

/// Exists while all work is halted (`Request::Halt`): the daemon starts no session.
pub fn halted_file(home: &Path) -> PathBuf {
    home.join("halted")
}

/// Remote nodes known to this machine (`core::client::nodes`).
pub fn nodes_file(home: &Path) -> PathBuf {
    home.join("nodes.json")
}

pub fn logs_dir(home: &Path) -> PathBuf {
    home.join("logs")
}

/// All output history files for a session: active log, rotated segments, old `.deleted`,
/// the `.dropped` byte count of deleted segments, headless `.stderr`, and `.wire.jsonl` dumps.
pub fn session_logs(logs: &Path, id: &str) -> Vec<PathBuf> {
    let mut v = vec![
        logs.join(format!("{id}.log")),
        logs.join(format!("{id}.log.deleted")),
        logs.join(format!("{id}.log.dropped")),
        logs.join(format!("{id}.stderr")),
        logs.join(format!("{id}.wire.jsonl")),
    ];
    v.extend((1..=4).map(|g| logs.join(format!("{id}.log.{g}"))));
    v
}

/// Creates the home and makes it private: it holds terminal logs (tokens and keys agents
/// printed) and the daemon socket (anyone who can connect can launch commands as the user).
/// Created with the default 755 it let every local user read the logs.
pub fn ensure_home(home: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(logs_dir(home))
        .with_context(|| format!("create {}", home.display()))?;
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("chmod {}", home.display()))
}

/// Path of a project in Claude Code's store: every non-alphanumeric char → `-`
/// (`/a/b.c_d` → `-a-b-c-d`, checked against Claude Code 2.1).
pub fn claude_encode_path(workdir: &str) -> String {
    workdir
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

pub fn claude_projects_dir() -> PathBuf {
    if let Ok(v) = std::env::var("CLAUDE_CONFIG_DIR") {
        if !v.is_empty() {
            return Path::new(&v).join("projects");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home).join(".claude").join("projects")
}

/// Claude Code's folder for the conversations started in `cwd`.
pub fn claude_project_dir(cwd: &str) -> PathBuf {
    claude_projects_dir().join(claude_encode_path(cwd))
}

/// Subagent transcripts of the conversation whose transcript is `transcript`.
pub fn claude_subagents_dir(transcript: &Path) -> PathBuf {
    transcript.with_extension("").join("subagents")
}

/// An exclusive flock on `path` (created if missing); released when the file drops.
pub(crate) fn lock_file(path: &Path) -> anyhow::Result<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    lock.lock()?;
    Ok(lock)
}

pub fn opencode_db_path() -> PathBuf {
    if let Ok(v) = std::env::var("XDG_DATA_HOME") {
        if !v.is_empty() {
            return Path::new(&v).join("opencode").join("opencode.db");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home)
        .join(".local")
        .join("share")
        .join("opencode")
        .join("opencode.db")
}

/// Antigravity CLI (`agy`) data directory (`~/.gemini/antigravity-cli`).
pub fn agy_data_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home).join(".gemini").join("antigravity-cli")
}

/// Antigravity CLI conversation summaries SQLite database.
pub fn agy_summaries_db_path() -> PathBuf {
    agy_data_dir().join("conversation_summaries.db")
}

/// OpenAI Codex CLI sessions directory (`$CODEX_HOME/sessions` or `~/.codex/sessions`).
pub fn codex_sessions_dir() -> PathBuf {
    if let Ok(v) = std::env::var("CODEX_HOME") {
        if !v.is_empty() {
            return Path::new(&v).join("sessions");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home).join(".codex").join("sessions")
}

/// Per-conversation SQLite database of an `agy` session (`conversations/<id>.db`).
pub fn agy_conversation_db_path(id: &str) -> PathBuf {
    agy_data_dir()
        .join("conversations")
        .join(format!("{id}.db"))
}

/// Transcript JSONL of an `agy` session (`brain/<id>/.system_generated/logs/transcript.jsonl`).
pub fn agy_transcript_path(id: &str) -> PathBuf {
    agy_data_dir()
        .join("brain")
        .join(id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

enum AtomicSync {
    None,
    File,
    FileAndParentDir,
}

#[cfg(test)]
std::thread_local! {
    static TEST_FILE_SYNCS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEST_DIR_SYNCS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn sync_parent_dir(path: &Path) -> std::io::Result<()> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    #[cfg(test)]
    TEST_DIR_SYNCS.with(|c| c.set(c.get() + 1));
    std::fs::File::open(dir)?.sync_all()
}

fn atomic_write_with_sync(path: &Path, data: &[u8], sync: AtomicSync) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    // unique tmp: concurrent writers to the same file do not interfere with each other
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let res = (|| -> Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        if matches!(sync, AtomicSync::File | AtomicSync::FileAndParentDir) {
            // without it a power cut after the rename can leave an empty file in place of the old one
            #[cfg(test)]
            TEST_FILE_SYNCS.with(|c| c.set(c.get() + 1));
            f.sync_all()?;
        }
        drop(f);
        std::fs::rename(&tmp, path)?;
        if matches!(sync, AtomicSync::FileAndParentDir) {
            sync_parent_dir(path)?;
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Atomic file write (tmp + rename) with no `fsync`, removing the temporary file on failure.
/// Use only for derived, reconstructible metadata on hot paths (e.g. `.log.dropped`).
pub fn atomic_write_nosync(path: &Path, data: &[u8]) -> Result<()> {
    atomic_write_with_sync(path, data, AtomicSync::None)
}

/// Atomic file write (tmp + file `fsync` + rename), removing the temporary file on failure.
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    atomic_write_with_sync(path, data, AtomicSync::File)
}

/// Crash-durable atomic file write (tmp + file `fsync` + rename + parent-directory `fsync`),
/// removing the temporary file on failure. Use for critical state files that must survive power
/// loss or abrupt daemon crashes.
pub fn atomic_write_durable(path: &Path, data: &[u8]) -> Result<()> {
    atomic_write_with_sync(path, data, AtomicSync::FileAndParentDir)
}

/// Reads a JSON state file. A file that does not parse (cut short by a crash or a power cut)
/// is moved aside to `<file>.bad` instead of being treated as empty — the next write would
/// otherwise overwrite it and the data (node list, roles) would be gone for good.
pub fn read_json_or_set_aside<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let data = std::fs::read(path).ok()?;
    match serde_json::from_slice(&data) {
        Ok(v) => Some(v),
        Err(e) => {
            let mut bad = path.as_os_str().to_owned();
            bad.push(".bad");
            eprintln!(
                "[protoagent] {} is damaged ({e}); kept as {:?}",
                path.display(),
                bad
            );
            let _ = std::fs::rename(path, &bad);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn claude_encode_path_replaces_every_non_alphanumeric() {
        assert_eq!(
            super::claude_encode_path("/home/me/.claude/my_proj"),
            "-home-me--claude-my-proj"
        );
    }

    #[test]
    fn claude_transcript_and_subagents_share_one_layout() {
        let t = crate::detect::claude_transcript("", "/w/a.b", "sid");
        assert!(t.ends_with("-w-a-b/sid.jsonl"), "{t:?}");
        assert_eq!(
            t.parent(),
            Some(super::claude_project_dir("/w/a.b").as_path())
        );
        assert!(super::claude_subagents_dir(&t).ends_with("-w-a-b/sid/subagents"));
    }

    #[test]
    fn atomic_write_cleans_up_tmp_file_on_error() {
        let dir = std::env::temp_dir().join(format!("pa-atomic-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        assert!(super::atomic_write(&target, b"hello").is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_logs_includes_stderr_and_wire_jsonl() {
        let logs = super::session_logs(std::path::Path::new("/logs"), "abc");
        assert!(logs.contains(&std::path::PathBuf::from("/logs/abc.stderr")));
        assert!(logs.contains(&std::path::PathBuf::from("/logs/abc.wire.jsonl")));
    }

    #[test]
    fn atomic_write_tiers_sync_file_and_parent_dir_as_specified() {
        let reset = || {
            super::TEST_FILE_SYNCS.with(|c| c.set(0));
            super::TEST_DIR_SYNCS.with(|c| c.set(0));
        };
        let counts = || {
            (
                super::TEST_FILE_SYNCS.with(std::cell::Cell::get),
                super::TEST_DIR_SYNCS.with(std::cell::Cell::get),
            )
        };

        let dir = std::env::temp_dir().join(format!("pa-atomic-tiers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("state.json");

        reset();
        super::atomic_write_nosync(&file, b"v1").unwrap();
        assert_eq!(counts(), (0, 0));
        assert_eq!(std::fs::read(&file).unwrap(), b"v1");

        reset();
        super::atomic_write(&file, b"v2").unwrap();
        assert_eq!(counts(), (1, 0));
        assert_eq!(std::fs::read(&file).unwrap(), b"v2");

        reset();
        super::atomic_write_durable(&file, b"v3").unwrap();
        assert_eq!(counts(), (1, 1));
        assert_eq!(std::fs::read(&file).unwrap(), b"v3");

        // Error cleanup leaves no .tmp.* files behind across tiers.
        let target_dir = dir.join("is-dir");
        std::fs::create_dir_all(&target_dir).unwrap();
        assert!(super::atomic_write_nosync(&target_dir, b"x").is_err());
        assert!(super::atomic_write_durable(&target_dir, b"x").is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        // Relative filename with empty parent resolves parent to `.` without failing.
        let rel = std::path::Path::new("state.json");
        assert_eq!(rel.parent(), Some(std::path::Path::new("")));
        assert!(rel.parent().filter(|p| !p.as_os_str().is_empty()).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
