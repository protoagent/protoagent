//! Antigravity CLI (`agy`) conversation store: `conversation_summaries.db` queries and cleanup.
//!
//! `conversation_summaries.db` is an internal SQLite index in WAL mode. All reads open it
//! read-only with a busy timeout and degrade to empty results on schema drift or missing files.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[cfg(feature = "sqlite")]
use super::{live_sessions, AgentSession, Marker};

/// A deduplicated model family reported by `agy models` (re-exported from `protoagent_protocol`).
pub use protoagent_protocol::CatalogModel as AgyModel;

/// Default TTL before a cached `agy-models.json` is considered stale.
pub const AGY_MODEL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

const AGY_MODEL_CACHE_VERSION: u32 = 3;
const AGY_EFFORT_ORDER: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AgyModelCache {
    #[serde(default)]
    version: u32,
    updated_at: u64,
    models: Vec<AgyModel>,
}

/// Parses tab-separated `agy models` output (`<raw_id>\t<display_label>`) into deduplicated
/// model families: the CLI flag ID is the raw slug with its effort suffix stripped
/// (e.g. `gemini-4-neon-high` → `gemini-4-neon`), because Effort is its own control and
/// `agy --model` rejects display names in headless mode.
pub fn parse_agy_models(output: &str) -> Vec<AgyModel> {
    let mut out: Vec<AgyModel> = Vec::new();
    for line in output.lines() {
        let Some((raw_id, display)) = line.split_once('\t') else {
            continue;
        };
        let raw_id = raw_id.trim();
        let display = display.trim();
        if raw_id.is_empty() || display.is_empty() {
            continue;
        }
        let (id, effort) = split_raw_effort_suffix(raw_id);
        let family = strip_effort_suffix(display);
        if id.is_empty() || family.is_empty() {
            continue;
        }
        if let Some(existing) = out.iter_mut().find(|m| m.id == id) {
            if let Some(eff) = effort {
                if !existing.efforts.iter().any(|e| e == eff) {
                    existing.efforts.push(eff.to_string());
                }
            }
            continue;
        }
        out.push(AgyModel {
            label: short_model_label(family),
            id: id.to_string(),
            efforts: effort.map(|e| vec![e.to_string()]).unwrap_or_default(),
        });
    }
    for m in &mut out {
        m.efforts.sort_by_key(|e| {
            AGY_EFFORT_ORDER
                .iter()
                .position(|x| x == e)
                .unwrap_or(usize::MAX)
        });
    }
    out
}

fn split_raw_effort_suffix(raw_id: &str) -> (&str, Option<&str>) {
    for eff in AGY_EFFORT_ORDER {
        if let Some(rest) = raw_id.strip_suffix(eff) {
            if let Some(base) = rest.strip_suffix('-') {
                return (base, Some(eff));
            }
        }
    }
    (raw_id, None)
}

fn strip_effort_suffix(label: &str) -> &str {
    for suffix in [
        " (None)",
        " (Low)",
        " (Medium)",
        " (High)",
        " (XHigh)",
        " (Max)",
    ] {
        if let Some(base) = label.strip_suffix(suffix) {
            return base.trim();
        }
    }
    label.trim()
}

fn cache_models_valid(models: &[AgyModel]) -> bool {
    !models.is_empty()
        && models
            .iter()
            .all(|m| !m.id.is_empty() && !m.id.chars().any(char::is_whitespace))
}

fn short_model_label(family: &str) -> String {
    if let Some(rest) = family.strip_prefix("Gemini 4 ") {
        return rest.to_string();
    }
    if let Some(rest) = family.strip_prefix("Gemini ") {
        // e.g. "Gemini 3.8 Flash" -> "Flash"
        if let Some((_, tail)) = rest.split_once(' ') {
            return tail.to_string();
        }
    }
    if let Some(rest) = family.strip_prefix("Claude ") {
        return rest.to_string();
    }
    family.to_string()
}

/// Loads cached `agy models` from `cache_path`, if present and valid.
pub fn load_cached_agy_models(cache_path: &Path) -> Option<Vec<AgyModel>> {
    let data = std::fs::read(cache_path).ok()?;
    let cache: AgyModelCache = serde_json::from_slice(&data).ok()?;
    cache_models_valid(&cache.models).then_some(cache.models)
}

/// Whether `cache_path` is missing, unreadable, invalid, outdated, or older than `ttl`.
pub fn agy_models_stale(cache_path: &Path, ttl: std::time::Duration) -> bool {
    let Ok(data) = std::fs::read(cache_path) else {
        return true;
    };
    let Ok(cache) = serde_json::from_slice::<AgyModelCache>(&data) else {
        return true;
    };
    if cache.version < AGY_MODEL_CACHE_VERSION || !cache_models_valid(&cache.models) {
        return true;
    }
    crate::time::unix_now().saturating_sub(cache.updated_at) >= ttl.as_secs()
}

pub(crate) fn strip_agy_env(cmd: &mut std::process::Command) {
    for (k, _) in std::env::vars() {
        if k.starts_with("ANTIGRAVITY_") {
            cmd.env_remove(k);
        }
    }
}

/// Runs `agy models` (via `protoagent_sys::output`), parses the result, and atomically writes
/// the cache to `cache_path`.
pub fn refresh_agy_models(cache_path: &Path) -> Result<Vec<AgyModel>> {
    let mut cmd = std::process::Command::new("agy");
    strip_agy_env(&mut cmd);
    cmd.arg("models");
    let out = protoagent_sys::output(&mut cmd).context("running agy models")?;
    anyhow::ensure!(
        out.status.success(),
        "agy models failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let models = parse_agy_models(&String::from_utf8_lossy(&out.stdout));
    anyhow::ensure!(!models.is_empty(), "agy models returned no models");
    let cache = AgyModelCache {
        version: AGY_MODEL_CACHE_VERSION,
        updated_at: crate::time::unix_now(),
        models: models.clone(),
    };
    crate::paths::atomic_write(cache_path, &serde_json::to_vec_pretty(&cache)?)?;
    Ok(models)
}

/// Custom `--agent <name>` definitions discovered from `~/.gemini/antigravity-cli/agents/*.md`
/// and `<workdir>/.gemini/agents/*.md`, sorted and deduplicated.
pub fn agy_custom_agents(workdir: Option<&Path>) -> Vec<String> {
    let user_dir = crate::paths::agy_data_dir().join("agents");
    let proj_dir = workdir.map(|w| w.join(".gemini").join("agents"));
    agy_custom_agents_in(&user_dir, proj_dir.as_deref())
}

fn agy_custom_agents_in(user_dir: &Path, proj_dir: Option<&Path>) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for dir in [Some(user_dir), proj_dir].into_iter().flatten() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().is_some_and(|e| e == "md") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if !stem.is_empty() && !stem.starts_with('.') {
                        names.insert(stem.to_string());
                    }
                }
            }
        }
    }
    names.into_iter().collect()
}

/// One child (subagent or `/swarm` worker) conversation of an `agy` session from
/// `conversation_summaries.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgySubagent {
    pub id: String,
    pub title: String,
    /// `RUNNING`, or `not_fully_idle`: its turn ended but it waits for its own subagents.
    pub running: bool,
    pub updated: i64,
    /// Optional `agent_name` (e.g. swarm worker roster name or custom agent profile).
    pub agent_name: String,
    /// True when the worker belongs to a `/swarm` group (`group_id` non-empty).
    pub is_swarm: bool,
}

#[cfg(feature = "sqlite")]
macro_rules! subagent_tree_by_parent_cte {
    () => {
        "WITH RECURSIVE tree(id) AS ( \
             SELECT conversation_id FROM conversation_summaries \
             WHERE parent_conversation_id = ?1 AND killed = 0 AND conversation_id != ?1 \
             UNION \
             SELECT c.conversation_id FROM conversation_summaries c \
             JOIN tree t ON c.parent_conversation_id = t.id \
             WHERE c.killed = 0 AND c.conversation_id != ?1 \
         ) "
    };
}

#[cfg(feature = "sqlite")]
macro_rules! subagent_tree_by_group_cte {
    () => {
        "WITH RECURSIVE tree(id) AS ( \
             SELECT conversation_id FROM conversation_summaries \
             WHERE killed = 0 AND conversation_id != ?1 \
               AND (parent_conversation_id = ?1 OR group_id = ?2) \
             UNION \
             SELECT c.conversation_id FROM conversation_summaries c \
             JOIN tree t ON c.parent_conversation_id = t.id \
             WHERE c.killed = 0 AND c.conversation_id != ?1 \
         ) "
    };
}

#[cfg(feature = "sqlite")]
const SUBAGENTS_RICH_BY_PARENT_SQL: &str = concat!(
    subagent_tree_by_parent_cte!(),
    "SELECT c.conversation_id, c.title, c.preview, \
            c.status = 'CASCADE_RUN_STATUS_RUNNING' OR c.not_fully_idle, \
            c.last_modified_time, c.agent_name, c.group_id \
     FROM tree t \
     JOIN conversation_summaries c ON c.conversation_id = t.id \
     ORDER BY c.last_modified_time ASC"
);

#[cfg(feature = "sqlite")]
const SUBAGENTS_RICH_BY_GROUP_SQL: &str = concat!(
    subagent_tree_by_group_cte!(),
    "SELECT c.conversation_id, c.title, c.preview, \
            c.status = 'CASCADE_RUN_STATUS_RUNNING' OR c.not_fully_idle, \
            c.last_modified_time, c.agent_name, c.group_id \
     FROM tree t \
     JOIN conversation_summaries c ON c.conversation_id = t.id \
     ORDER BY c.last_modified_time ASC"
);

#[cfg(feature = "sqlite")]
const SUBAGENTS_LEGACY_BY_PARENT_SQL: &str = concat!(
    subagent_tree_by_parent_cte!(),
    "SELECT c.conversation_id, c.title, c.preview, \
            c.status = 'CASCADE_RUN_STATUS_RUNNING', c.last_modified_time \
     FROM tree t \
     JOIN conversation_summaries c ON c.conversation_id = t.id \
     ORDER BY c.last_modified_time ASC"
);

#[cfg(feature = "sqlite")]
const SUBAGENT_COUNT_BY_PARENT_SQL: &str = concat!(
    subagent_tree_by_parent_cte!(),
    "SELECT COUNT(*), COALESCE(SUM(c.status = 'CASCADE_RUN_STATUS_RUNNING' OR c.not_fully_idle), 0) \
     FROM tree t \
     JOIN conversation_summaries c ON c.conversation_id = t.id"
);

#[cfg(feature = "sqlite")]
const SUBAGENT_COUNT_BY_GROUP_SQL: &str = concat!(
    subagent_tree_by_group_cte!(),
    "SELECT COUNT(*), COALESCE(SUM(c.status = 'CASCADE_RUN_STATUS_RUNNING' OR c.not_fully_idle), 0) \
     FROM tree t \
     JOIN conversation_summaries c ON c.conversation_id = t.id"
);

/// For schemas without `group_id` or `not_fully_idle`.
#[cfg(feature = "sqlite")]
const SUBAGENT_COUNT_LEGACY_SQL: &str = concat!(
    subagent_tree_by_parent_cte!(),
    "SELECT COUNT(*), COALESCE(SUM(c.status = 'CASCADE_RUN_STATUS_RUNNING'), 0) \
     FROM tree t \
     JOIN conversation_summaries c ON c.conversation_id = t.id"
);

#[cfg(feature = "sqlite")]
fn parent_group_id(conn: &rusqlite::Connection, parent_id: &str) -> String {
    conn.query_row(
        "SELECT group_id FROM conversation_summaries WHERE conversation_id = ?1",
        [parent_id],
        |r| r.get(0),
    )
    .unwrap_or_default()
}

#[cfg(feature = "sqlite")]
/// Child (subagent and `/swarm` worker) conversations of `parent_id` across the full recursive
/// tree in `conversation_summaries.db`, oldest first.
pub fn agy_subagents(db: &str, parent_id: &str) -> Vec<AgySubagent> {
    if parent_id.is_empty() {
        return Vec::new();
    }
    let Some(conn) = open_ro(db) else {
        return Vec::new();
    };
    let parent_group = parent_group_id(&conn, parent_id);

    // Rich query with `agent_name`, `group_id` and `not_fully_idle` (gracefully falls back on older schemas).
    if let Ok(mut stmt) = conn.prepare(if parent_group.is_empty() {
        SUBAGENTS_RICH_BY_PARENT_SQL
    } else {
        SUBAGENTS_RICH_BY_GROUP_SQL
    }) {
        let map_row = |r: &rusqlite::Row<'_>| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        };
        let rows: Vec<_> = if parent_group.is_empty() {
            stmt.query_map([parent_id], map_row)
                .map(|it| it.flatten().collect())
                .unwrap_or_default()
        } else {
            stmt.query_map([parent_id, parent_group.as_str()], map_row)
                .map(|it| it.flatten().collect())
                .unwrap_or_default()
        };
        return rows
            .into_iter()
            .map(
                |(id, title, preview, running, ts, agent_name, group_id)| AgySubagent {
                    id,
                    title: pick_title(&title, &preview),
                    running,
                    updated: crate::time::secs(&ts).unwrap_or(0),
                    agent_name: agent_name.trim().to_string(),
                    is_swarm: !group_id.trim().is_empty(),
                },
            )
            .collect();
    }

    let Ok(mut stmt) = conn.prepare(SUBAGENTS_LEGACY_BY_PARENT_SQL) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([parent_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, bool>(3)?,
            r.get::<_, String>(4)?,
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .map(|(id, title, preview, running, ts)| AgySubagent {
            id,
            title: pick_title(&title, &preview),
            running,
            updated: crate::time::secs(&ts).unwrap_or(0),
            agent_name: String::new(),
            is_swarm: false,
        })
        .collect()
}

/// `(total, active)` subagent count for `parent_id` across the full recursive tree in
/// `conversation_summaries.db`. Total is every descendant with `killed = 0`, finished ones
/// included; active is those `RUNNING` or `not_fully_idle` (waiting for their own subagents).
#[cfg(feature = "sqlite")]
pub fn agy_subagent_counts(
    db: &str,
    parent_id: &str,
    _active_within: std::time::Duration,
) -> (u64, u64) {
    if parent_id.is_empty() {
        return (0, 0);
    }
    with_cached_subagent_conn(db, |conn| query_subagent_counts(conn, parent_id)).unwrap_or((0, 0))
}

/// Without the `sqlite` feature there is no `conversation_summaries.db` reader: no subagents.
#[cfg(not(feature = "sqlite"))]
pub fn agy_subagent_counts(
    _db: &str,
    _parent_id: &str,
    _active_within: std::time::Duration,
) -> (u64, u64) {
    (0, 0)
}

#[cfg(feature = "sqlite")]
fn db_inode(db: &str) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(db).ok().map(|m| m.ino())
}

#[cfg(feature = "sqlite")]
fn with_cached_subagent_conn<T>(
    db: &str,
    f: impl Fn(&rusqlite::Connection) -> Result<T, rusqlite::Error>,
) -> Option<T> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    const MAX_CONNS: usize = 16;
    type ConnMap = HashMap<String, (u64, rusqlite::Connection)>;
    static SUBAGENT_CONNS: OnceLock<Mutex<ConnMap>> = OnceLock::new();

    let ino = db_inode(db)?;
    let mutex = SUBAGENT_CONNS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = mutex.lock().unwrap();
    let stale = map
        .get(db)
        .is_some_and(|(cached_ino, _)| *cached_ino != ino);
    if stale {
        map.remove(db);
    }
    if !map.contains_key(db) {
        if map.len() >= MAX_CONNS {
            map.clear();
        }
        let conn = open_ro(db)?;
        map.insert(db.to_string(), (ino, conn));
    }
    let res = map.get(db).and_then(|(_, conn)| f(conn).ok());
    if res.is_none() {
        // Reopen once on error (e.g. rotated/replaced DB or transient schema change).
        map.remove(db);
        let conn = open_ro(db)?;
        let retry = f(&conn).ok()?;
        map.insert(db.to_string(), (ino, conn));
        return Some(retry);
    }
    res
}

#[cfg(feature = "sqlite")]
fn query_subagent_counts(
    conn: &rusqlite::Connection,
    parent_id: &str,
) -> Result<(u64, u64), rusqlite::Error> {
    let parent_group = parent_group_id(conn, parent_id);
    let counts = |r: &rusqlite::Row<'_>| {
        Ok((
            r.get::<_, i64>(0)?.max(0) as u64,
            r.get::<_, i64>(1)?.max(0) as u64,
        ))
    };
    if parent_group.is_empty() {
        let mut stmt = conn
            .prepare_cached(SUBAGENT_COUNT_BY_PARENT_SQL)
            .or_else(|_| conn.prepare_cached(SUBAGENT_COUNT_LEGACY_SQL))?;
        stmt.query_row([parent_id], counts)
    } else {
        let mut stmt = conn.prepare_cached(SUBAGENT_COUNT_BY_GROUP_SQL)?;
        stmt.query_row([parent_id, parent_group.as_str()], counts)
    }
}

/// Resolves the `agy` data directory from a profile's `detect.db` path (or default).
pub fn agy_data_dir_from_db(db: &str) -> PathBuf {
    let expanded = if let Some(rest) = db.strip_prefix("~/") {
        std::env::var("HOME")
            .map(|h| format!("{h}/{rest}"))
            .unwrap_or_else(|_| db.to_string())
    } else {
        db.to_string()
    };
    let p = Path::new(&expanded);
    if !expanded.is_empty() {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                return parent.to_path_buf();
            }
        }
    }
    crate::paths::agy_data_dir()
}

/// Checks if an open file path is an `agy` conversation presence lock (`presence/<id>.lock`,
/// preferred: `true`) or conversation SQLite database (`conversations/<id>.db`, fallback: `false`).
fn agy_id_from_open_file(
    path: &Path,
    presence_dir: &Path,
    conversations_dir: &Path,
) -> Option<(bool, String)> {
    let extract = |dir: &Path, suffix: &str| -> Option<String> {
        let rel = path.strip_prefix(dir).ok()?;
        if rel.components().count() != 1 {
            return None;
        }
        let name = rel.to_str()?;
        let stem = name.strip_suffix(suffix)?;
        (!stem.is_empty() && !stem.contains(['/', '\\', '.'])).then(|| stem.to_string())
    };
    if let Some(id) = extract(presence_dir, ".lock") {
        return Some((true, id));
    }
    extract(conversations_dir, ".db").map(|id| (false, id))
}

/// Finds the exact `agy` conversation id owned by a live session process tree (`session_pid`)
/// by inspecting open file descriptors for `presence/<id>.lock` (preferred) or
/// `conversations/<id>.db` (fallback) under `data_dir`.
pub fn agy_session_id_for_pid(session_pid: i32, data_dir: &Path) -> Option<String> {
    if session_pid <= 0 {
        return None;
    }
    let mut dirs = vec![(data_dir.join("presence"), data_dir.join("conversations"))];
    if let Ok(canon) = std::fs::canonicalize(data_dir) {
        if canon != data_dir {
            dirs.push((canon.join("presence"), canon.join("conversations")));
        }
    }
    let mut db_fallback: Option<String> = None;
    for pid in protoagent_sys::session_members(session_pid) {
        for path in protoagent_sys::open_files(pid) {
            for (presence_dir, conversations_dir) in &dirs {
                if let Some((is_presence, id)) =
                    agy_id_from_open_file(&path, presence_dir, conversations_dir)
                {
                    if is_presence {
                        return Some(id);
                    }
                    if db_fallback.is_none() {
                        db_fallback = Some(id);
                    }
                }
            }
        }
    }
    db_fallback
}

#[cfg(feature = "sqlite")]
/// Copies an `agy` conversation SQLite DB to `dst` as a single self-contained file via
/// `VACUUM INTO` (folding any `-wal` journal), falling back to a plain file copy.
pub fn agy_snapshot_db(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(dst);
    let vacuum_ok = open_ro(&src.to_string_lossy()).is_some_and(|conn| {
        conn.execute("VACUUM INTO ?1", [dst.to_string_lossy().as_ref()])
            .is_ok()
    });
    if !vacuum_ok || !dst.exists() {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
/// Exports the `conversation_summaries` metadata row for `sid` so a cross-node move can
/// re-index it on the target node with the new `workspace_uris`.
pub fn agy_export_summary(db: &Path, sid: &str) -> Option<serde_json::Value> {
    let conn = open_ro(&db.to_string_lossy())?;
    conn.query_row(
        "SELECT title, preview, step_count, last_modified_time, status, source, agent_name, \
                last_user_input_time, last_user_input_step_index \
         FROM conversation_summaries WHERE conversation_id = ?1",
        [sid],
        |r| {
            Ok(serde_json::json!({
                "title": r.get::<_, String>(0).unwrap_or_default(),
                "preview": r.get::<_, String>(1).unwrap_or_default(),
                "step_count": r.get::<_, i64>(2).unwrap_or(0),
                "last_modified_time": r.get::<_, String>(3).unwrap_or_default(),
                "status": r.get::<_, String>(4).unwrap_or_default(),
                "source": r.get::<_, String>(5).unwrap_or_default(),
                "agent_name": r.get::<_, String>(6).unwrap_or_default(),
                "last_user_input_time": r.get::<_, String>(7).unwrap_or_default(),
                "last_user_input_step_index": r.get::<_, i64>(8).unwrap_or(-1),
            }))
        },
    )
    .ok()
}

#[cfg(feature = "sqlite")]
/// Best-effort upsert of a moved conversation's metadata row into the target node's
/// `conversation_summaries.db`, rewriting `workspace_uris` to point at `cwd`.
pub fn agy_import_summary(db: &Path, sid: &str, cwd: &str, summary: &serde_json::Value) {
    if !db.exists() {
        return;
    }
    let Ok(conn) = rusqlite::Connection::open(db) else {
        return;
    };
    let _ = conn.execute_batch("PRAGMA busy_timeout=2000");
    let uris = serde_json::to_string(&[path_to_file_uri(cwd)]).unwrap_or_else(|_| "[]".into());
    let now = protoagent_protocol::now_rfc3339();
    let title = summary["title"].as_str().unwrap_or_default();
    let preview = summary["preview"].as_str().unwrap_or_default();
    let step_count = summary["step_count"].as_i64().unwrap_or(0);
    let last_mod = summary["last_modified_time"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&now);
    let status = summary["status"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("CASCADE_RUN_STATUS_IDLE");
    let source = summary["source"].as_str().unwrap_or_default();
    let agent_name = summary["agent_name"].as_str().unwrap_or_default();
    let last_input = summary["last_user_input_time"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(last_mod);
    let last_input_step = summary["last_user_input_step_index"].as_i64().unwrap_or(-1);
    let _ = conn.execute(
        "INSERT OR REPLACE INTO conversation_summaries \
         (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, \
          status, source, agent_name, last_user_input_time, last_user_input_step_index) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        rusqlite::params![
            sid,
            title,
            preview,
            step_count,
            last_mod,
            uris,
            status,
            source,
            agent_name,
            last_input,
            last_input_step,
        ],
    );
}

#[cfg(feature = "sqlite")]
fn path_to_file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(feature = "sqlite")]
/// Best-effort title/preview from `conversation_summaries.db` for fallback summaries.
pub fn agy_summary_text(db: &str, conversation_id: &str) -> Option<String> {
    let conn = open_ro(db)?;
    let (title, preview): (String, String) = conn
        .query_row(
            "SELECT title, preview FROM conversation_summaries WHERE conversation_id = ?1",
            [conversation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let t = pick_title(&title, &preview);
    (!t.is_empty()).then_some(t)
}

#[cfg(feature = "sqlite")]
fn open_ro(db: &str) -> Option<rusqlite::Connection> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    let _ = conn.execute_batch("PRAGMA busy_timeout=2000");
    Some(conn)
}

#[cfg(feature = "sqlite")]
/// Checks whether a session exists either in `conversation_summaries.db` or as a per-conversation
/// database `conversations/<id>.db` next to it.
pub(crate) fn session_exists(db: &str, session_id: &str) -> bool {
    if let Some(conn) = open_ro(db) {
        let found = conn
            .query_row(
                "SELECT 1 FROM conversation_summaries WHERE conversation_id = ?1",
                [session_id],
                |_| Ok(()),
            )
            .is_ok();
        if found {
            return true;
        }
    }
    Path::new(db)
        .parent()
        .map(|dir| dir.join("conversations").join(format!("{session_id}.db")))
        .is_some_and(|p| p.is_file())
}

#[cfg(feature = "sqlite")]
pub(crate) fn snapshot(db_path: &str, workdir: &str) -> Marker {
    let mut time = 0i64;
    let mut known = Vec::new();
    let Some(conn) = open_ro(db_path) else {
        return Marker::Agy {
            db_path: db_path.to_string(),
            time,
            known,
        };
    };
    let norm_wd = normalize_path(workdir);
    let patterns = sql_workdir_patterns(&norm_wd);
    let q = workdir_filter_sql(
        "SELECT conversation_id, last_modified_time, workspace_uris \
         FROM conversation_summaries \
         WHERE parent_conversation_id = '' AND nesting_depth = 0 AND killed = 0",
        &patterns,
        "",
    );
    let Ok(mut stmt) = conn.prepare(&q) else {
        return Marker::Agy {
            db_path: db_path.to_string(),
            time,
            known,
        };
    };
    let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(patterns.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) else {
        return Marker::Agy {
            db_path: db_path.to_string(),
            time,
            known,
        };
    };
    for (id, ts, uris) in rows.flatten() {
        if matches_workdir(&uris, &norm_wd) {
            if let Some(secs) = crate::time::secs(&ts) {
                time = time.max(secs);
            }
            known.push(id);
        }
    }
    Marker::Agy {
        db_path: db_path.to_string(),
        time,
        known,
    }
}

#[cfg(feature = "sqlite")]
pub(crate) fn probe(workdir: &str, before: &Marker) -> Result<Option<String>> {
    use std::collections::{HashMap, HashSet};
    let Marker::Agy { db_path, known, .. } = before else {
        return Ok(None);
    };
    let Some(conn) = open_ro(db_path) else {
        return Ok(None);
    };
    let norm_wd = normalize_path(workdir);
    let patterns = sql_workdir_patterns(&norm_wd);
    let use_not_in = !known.is_empty() && known.len() <= 500;
    let mut base = String::from(
        "SELECT conversation_id, last_modified_time, workspace_uris \
         FROM conversation_summaries \
         WHERE parent_conversation_id = '' AND nesting_depth = 0 AND killed = 0",
    );
    let mut params: Vec<String> = Vec::with_capacity(patterns.len() + known.len());
    if use_not_in {
        base.push_str(" AND conversation_id NOT IN (");
        for i in 0..known.len() {
            if i > 0 {
                base.push(',');
            }
            base.push('?');
        }
        base.push(')');
        params.extend(known.iter().cloned());
    }
    params.extend(patterns.iter().cloned());
    let q = workdir_filter_sql(&base, &patterns, " ORDER BY last_modified_time DESC");
    let Ok(mut stmt) = conn.prepare(&q) else {
        return Ok(None);
    };
    let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) else {
        return Ok(None);
    };
    let known_set: HashSet<&str> = known.iter().map(String::as_str).collect();
    // Lazily scan `/proc` + lockfiles only when a candidate row actually matches `workdir`.
    let mut live: Option<HashMap<String, String>> = None;
    let newest = rows
        .flatten()
        .filter(|(id, _, uris)| {
            if known_set.contains(id.as_str()) || !matches_workdir(uris, &norm_wd) {
                return false;
            }
            let live_map = live.get_or_insert_with(live_sessions);
            live_map.get(id).is_none_or(|h| h == "protoagent")
        })
        .max_by_key(|(_, ts, _)| crate::time::secs(ts).unwrap_or(0));
    Ok(newest.map(|(id, _, _)| id))
}

#[cfg(feature = "sqlite")]
pub(crate) fn list_sessions(db: &str, workdir: &str) -> Vec<AgentSession> {
    let Some(conn) = open_ro(db) else {
        return Vec::new();
    };
    let norm_wd = normalize_path(workdir);
    let patterns = sql_workdir_patterns(&norm_wd);
    let q = workdir_filter_sql(
        "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, status \
         FROM conversation_summaries \
         WHERE parent_conversation_id = '' AND nesting_depth = 0 AND killed = 0",
        &patterns,
        "",
    );
    let Ok(mut stmt) = conn.prepare(&q) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(patterns.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    }) else {
        return Vec::new();
    };
    let now = crate::time::unix_now() as i64;
    rows.flatten()
        .filter(|(_, _, _, _, uris, _)| matches_workdir(uris, &norm_wd))
        .map(|(id, title, preview, ts, _, status)| {
            let updated = crate::time::secs(&ts).unwrap_or(0);
            let title = pick_title(&title, &preview);
            let busy = status == "CASCADE_RUN_STATUS_RUNNING" || (now - updated < 60);
            let turns = transcript_turns(&id);
            AgentSession {
                id,
                title,
                updated,
                turns,
                busy,
                live_in: None,
            }
        })
        .collect()
}

#[cfg(feature = "sqlite")]
pub(crate) fn session_titles(db: &str, sessions: &[(&str, &str)]) -> Vec<(String, String)> {
    if sessions.is_empty() {
        return Vec::new();
    }
    let Some(conn) = open_ro(db) else {
        return Vec::new();
    };
    let marks = vec!["?"; sessions.len()].join(",");
    let q = format!(
        "SELECT conversation_id, title, preview FROM conversation_summaries \
         WHERE conversation_id IN ({marks})"
    );
    let Ok(mut stmt) = conn.prepare(&q) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(
        rusqlite::params_from_iter(sessions.iter().map(|&(_, id)| id)),
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        },
    ) else {
        return Vec::new();
    };
    rows.flatten()
        .filter_map(|(id, title, preview)| {
            let t = pick_title(&title, &preview);
            (!t.is_empty()).then_some((id, t))
        })
        .collect()
}

/// User turn counts of `agy` conversations from their `transcript.jsonl`, cached by mtime.
pub(crate) fn session_turns(sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
    sessions
        .iter()
        .filter_map(|&(_, id)| {
            let n = transcript_turns(id);
            (n > 0).then(|| (id.to_string(), n))
        })
        .collect()
}

fn transcript_turns(id: &str) -> u32 {
    let path = crate::paths::agy_transcript_path(id);
    transcript_turns_at(&path)
}

fn transcript_turns_at(path: &Path) -> u32 {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const IDLE: Duration = Duration::from_secs(3600);
    type Cache = HashMap<PathBuf, (i64, u32, Instant)>;
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    let Ok(mt) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return 0;
    };
    let Ok(dur) = mt.duration_since(std::time::UNIX_EPOCH) else {
        return 0;
    };
    let mtime_ns = dur.as_nanos() as i64;

    if let Some((m, turns, used)) = CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .get_mut(path)
    {
        if *m == mtime_ns {
            *used = Instant::now();
            return *turns;
        }
    }

    let turns = count_agy_turns(path);
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if !cache.contains_key(path) {
        cache.retain(|_, e| e.2.elapsed() < IDLE);
    }
    cache.insert(path.to_path_buf(), (mtime_ns, turns, Instant::now()));
    turns
}

fn count_agy_turns(path: &Path) -> u32 {
    use std::io::{BufRead, BufReader};
    let Ok(f) = std::fs::File::open(path) else {
        return 0;
    };
    let mut reader = BufReader::new(f);
    let mut line = String::new();
    let mut turns: u32 = 0;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if !line.contains("\"USER_INPUT\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if v["type"].as_str() == Some("USER_INPUT") {
            let raw = v["content"].as_str().unwrap_or_default();
            if !crate::activity::agy::extract_user_request(raw).is_empty() {
                turns = turns.saturating_add(1);
            }
        }
    }
    turns
}

/// Removes an `agy` conversation via `agy conversations clean --yes <id>` (using `spawn_own` so
/// the daemon's subreaper does not race with its exit).
pub(crate) fn delete_session(id: &str) -> Result<()> {
    anyhow::ensure!(!id.starts_with('-'), "bad conversation id {id:?}");
    let mut cmd = std::process::Command::new("agy");
    strip_agy_env(&mut cmd);
    cmd.args(["conversations", "clean", "--yes", id]);
    let out = protoagent_sys::output(&mut cmd).context("running agy conversations clean")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("agy conversations clean failed: {}", stderr.trim());
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
fn pick_title(title: &str, preview: &str) -> String {
    let t = title.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    let p = preview.trim();
    p.lines().next().unwrap_or(p).trim().to_string()
}

#[cfg(feature = "sqlite")]
struct NormPath {
    raw: String,
    canon: Option<PathBuf>,
}

#[cfg(feature = "sqlite")]
fn cached_canonicalize(p: &str) -> Option<PathBuf> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const TTL: Duration = Duration::from_secs(60);
    const PRUNE_AT: usize = 256;
    const HARD_CAP: usize = 512;

    type Cache = HashMap<String, (Option<PathBuf>, Instant)>;
    static CANON_CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    let now = Instant::now();
    {
        let cache = CANON_CACHE.lock().unwrap();
        if let Some((path, at)) = cache.as_ref().and_then(|c| c.get(p)) {
            if now.duration_since(*at) < TTL {
                return path.clone();
            }
        }
    }
    let resolved = std::fs::canonicalize(p).ok();
    let mut cache = CANON_CACHE.lock().unwrap();
    let map = cache.get_or_insert_with(HashMap::new);
    if map.len() > PRUNE_AT {
        map.retain(|_, (_, at)| now.duration_since(*at) < TTL);
    }
    if map.len() > HARD_CAP {
        map.clear();
    }
    map.insert(p.to_string(), (resolved.clone(), now));
    resolved
}

#[cfg(feature = "sqlite")]
fn sql_like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(feature = "sqlite")]
fn sql_workdir_patterns(wd: &NormPath) -> Vec<String> {
    if wd.raw.is_empty() || wd.raw == "/" {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        if raw.is_empty() || raw == "/" {
            return;
        }
        let pat = format!("%{}%", sql_like_escape(raw));
        if !out.contains(&pat) {
            out.push(pat);
        }
        if raw.contains(' ') {
            let encoded = raw.replace(' ', "%20");
            let epat = format!("%{}%", sql_like_escape(&encoded));
            if !out.contains(&epat) {
                out.push(epat);
            }
        }
    };
    push(&wd.raw);
    if let Some(stripped) = wd.raw.strip_prefix("/private") {
        push(stripped);
    }
    if let Some(canon) = &wd.canon {
        if let Some(s) = canon.to_str() {
            let trimmed = trim_trailing_slash(s);
            push(trimmed);
            if let Some(stripped) = trimmed.strip_prefix("/private") {
                push(stripped);
            }
        }
    }
    out
}

#[cfg(feature = "sqlite")]
fn workdir_filter_sql(base: &str, patterns: &[String], suffix: &str) -> String {
    let mut q = String::from(base);
    if !patterns.is_empty() {
        q.push_str(" AND (");
        for i in 0..patterns.len() {
            if i > 0 {
                q.push_str(" OR ");
            }
            q.push_str("workspace_uris LIKE ? ESCAPE '\\'");
        }
        q.push(')');
    }
    q.push_str(suffix);
    q
}

#[cfg(feature = "sqlite")]
fn normalize_path(p: &str) -> NormPath {
    let raw = trim_trailing_slash(p).to_string();
    let canon = cached_canonicalize(p);
    NormPath { raw, canon }
}

#[cfg(feature = "sqlite")]
fn trim_trailing_slash(p: &str) -> &str {
    if p == "/" {
        p
    } else {
        p.trim_end_matches('/')
    }
}

#[cfg(feature = "sqlite")]
/// Matches a JSON array of `file://` URIs (e.g. `["file:///Users/mike/proj"]`) against `workdir`.
fn matches_workdir(workspace_uris_json: &str, wd: &NormPath) -> bool {
    let Ok(uris) = serde_json::from_str::<Vec<String>>(workspace_uris_json) else {
        return false;
    };
    uris.iter().any(|u| {
        let Some(rest) = u.strip_prefix("file://") else {
            return false;
        };
        let decoded = percent_decode(rest);
        let trimmed = trim_trailing_slash(&decoded);
        if trimmed == wd.raw {
            return true;
        }
        if let Some(canon_wd) = &wd.canon {
            if let Some(canon_uri) = cached_canonicalize(trimmed) {
                return canon_uri == *canon_wd;
            }
        }
        false
    })
}

#[cfg(feature = "sqlite")]
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(feature = "sqlite")]
fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Without the `sqlite` feature there is no `conversation_summaries.db` reader: no subagents.
#[cfg(not(feature = "sqlite"))]
pub fn agy_subagents(_db: &str, _parent_id: &str) -> Vec<AgySubagent> {
    Vec::new()
}

/// Without the `sqlite` feature the DB cannot be vacuumed: a plain file copy.
#[cfg(not(feature = "sqlite"))]
pub fn agy_snapshot_db(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    Ok(())
}

/// Without the `sqlite` feature there is no metadata row to export.
#[cfg(not(feature = "sqlite"))]
pub fn agy_export_summary(_db: &Path, _sid: &str) -> Option<serde_json::Value> {
    None
}

/// Without the `sqlite` feature the metadata row is not imported.
#[cfg(not(feature = "sqlite"))]
pub fn agy_import_summary(_db: &Path, _sid: &str, _cwd: &str, _summary: &serde_json::Value) {}

/// Without the `sqlite` feature there is no title to read.
#[cfg(not(feature = "sqlite"))]
pub fn agy_summary_text(_db: &str, _conversation_id: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "sqlite")]
    use crate::detect;
    #[cfg(feature = "sqlite")]
    use crate::profiles::{DetectKind, Profile};

    #[cfg(feature = "sqlite")]
    fn make_db(tag: &str) -> (PathBuf, Profile) {
        let dir = std::env::temp_dir().join(format!("pa-agy-detect-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id text PRIMARY KEY,
                title text NOT NULL DEFAULT '',
                preview text NOT NULL DEFAULT '',
                last_modified_time datetime NOT NULL,
                workspace_uris text NOT NULL,
                status text NOT NULL DEFAULT '',
                parent_conversation_id text NOT NULL DEFAULT '',
                nesting_depth integer NOT NULL DEFAULT 0,
                killed numeric NOT NULL DEFAULT false
            );",
        )
        .unwrap();
        let mut profile = Profile::builtin("agy").unwrap();
        profile.detect.kind = DetectKind::Agy;
        profile.detect.db = db.to_string_lossy().into_owned();
        (dir, profile)
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(feature = "sqlite")]
    fn insert_row(
        db: &str,
        id: &str,
        title: &str,
        preview: &str,
        ts: &str,
        uris: &str,
        status: &str,
        parent: &str,
    ) {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries \
             (conversation_id, title, preview, last_modified_time, workspace_uris, status, parent_conversation_id, nesting_depth, killed) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
            rusqlite::params![
                id,
                title,
                preview,
                ts,
                uris,
                status,
                parent,
                if parent.is_empty() { 0 } else { 1 }
            ],
        )
        .unwrap();
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn snapshot_probe_list_titles_and_exists() {
        let (dir, profile) = make_db("full");
        let wd = "/Users/mike/my project";
        let uris = r#"["file:///Users/mike/my%20project"]"#;
        let other_uris = r#"["file:///Users/mike/my%20project-2"]"#;

        insert_row(
            &profile.detect.db,
            "old-1",
            "Old chat",
            "",
            "2026-11-28 10:00:00+00:00",
            uris,
            "CASCADE_RUN_STATUS_IDLE",
            "",
        );
        // Subagent row must be ignored.
        insert_row(
            &profile.detect.db,
            "sub-1",
            "Subagent",
            "",
            "2026-11-28 11:00:00+00:00",
            uris,
            "CASCADE_RUN_STATUS_IDLE",
            "old-1",
        );
        // Different workspace with matching prefix must be ignored.
        insert_row(
            &profile.detect.db,
            "other-1",
            "Other",
            "",
            "2026-11-28 12:00:00+00:00",
            other_uris,
            "CASCADE_RUN_STATUS_IDLE",
            "",
        );

        let before = detect::snapshot(&profile, wd);
        let Marker::Agy { known, .. } = &before else {
            panic!("expected Marker::Agy, got {before:?}");
        };
        assert_eq!(known, &vec!["old-1".to_string()]);
        assert!(detect::session_exists(&profile, wd, "old-1"));
        assert!(!detect::session_exists(&profile, wd, "missing"));

        // Sibling conversations/<id>.db counts as existing even before summary index updates.
        std::fs::create_dir_all(dir.join("conversations")).unwrap();
        std::fs::write(dir.join("conversations/fresh.db"), b"").unwrap();
        assert!(detect::session_exists(&profile, wd, "fresh"));

        // New conversation appears after snapshot.
        insert_row(
            &profile.detect.db,
            "new-2",
            "",
            "First prompt line\nSecond line",
            "2026-11-29 05:24:08.555265+00:00",
            uris,
            "CASCADE_RUN_STATUS_RUNNING",
            "",
        );
        let found = probe(wd, &before).unwrap();
        assert_eq!(found.as_deref(), Some("new-2"));

        let listed = detect::list_sessions(&profile, wd);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "new-2");
        assert_eq!(listed[0].title, "First prompt line");
        assert!(listed[0].busy);
        assert_eq!(listed[1].id, "old-1");
        assert_eq!(listed[1].title, "Old chat");

        let titles = detect::session_titles(&profile, &[(wd, "old-1"), (wd, "new-2")]);
        assert_eq!(titles.len(), 2);
        assert!(titles.contains(&("old-1".into(), "Old chat".into())));
        assert!(titles.contains(&("new-2".into(), "First prompt line".into())));

        // Subagents & summary fallback
        insert_row(
            &profile.detect.db,
            "sub-2",
            "Research auth",
            "",
            "2026-11-29 05:25:00+00:00",
            uris,
            "CASCADE_RUN_STATUS_RUNNING",
            "new-2",
        );
        insert_row(
            &profile.detect.db,
            "sub-3",
            "Check tests",
            "",
            "2026-11-29 05:26:00+00:00",
            uris,
            "CASCADE_RUN_STATUS_IDLE",
            "new-2",
        );
        // Nested grandchild (IDLE, live) must be included in recursive tree.
        insert_row(
            &profile.detect.db,
            "sub-4",
            "Verify grandchild",
            "",
            "2026-11-29 05:27:00+00:00",
            uris,
            "CASCADE_RUN_STATUS_IDLE",
            "sub-2",
        );
        // Killed subagent (even with RUNNING status) must be excluded.
        insert_row(
            &profile.detect.db,
            "sub-killed",
            "Stopped child",
            "",
            "2026-11-29 05:28:00+00:00",
            uris,
            "CASCADE_RUN_STATUS_RUNNING",
            "new-2",
        );
        {
            let conn = rusqlite::Connection::open(&profile.detect.db).unwrap();
            conn.execute(
                "UPDATE conversation_summaries SET killed = 1 WHERE conversation_id = 'sub-killed'",
                [],
            )
            .unwrap();
        }
        let subs = agy_subagents(&profile.detect.db, "new-2");
        assert_eq!(subs.len(), 3);
        assert_eq!(subs[0].id, "sub-2");
        assert_eq!(subs[1].id, "sub-3");
        assert_eq!(subs[2].id, "sub-4");
        let (total, active) = agy_subagent_counts(
            &profile.detect.db,
            "new-2",
            std::time::Duration::from_secs(60),
        );
        assert_eq!(total, 3);
        assert_eq!(active, 1, "finished (IDLE) subagents are not active");
        // Repeated call hits the cached connection.
        assert_eq!(
            agy_subagent_counts(
                &profile.detect.db,
                "new-2",
                std::time::Duration::from_secs(60),
            ),
            (3, 1)
        );
        assert_eq!(
            agy_summary_text(&profile.detect.db, "old-1").as_deref(),
            Some("Old chat")
        );
        // Replacing the DB file invalidates the cached connection by inode (and tests legacy schema).
        let replacement = dir.join("replacement.db");
        {
            let rconn = rusqlite::Connection::open(&replacement).unwrap();
            rconn
                .execute_batch(
                    "CREATE TABLE conversation_summaries (
                        conversation_id TEXT PRIMARY KEY,
                        title TEXT,
                        preview TEXT,
                        last_modified_time TEXT,
                        workspace_uris TEXT,
                        parent_conversation_id TEXT,
                        nesting_depth INTEGER,
                        killed INTEGER,
                        status TEXT
                    );",
                )
                .unwrap();
            rconn
                .execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![
                        "sub-legacy",
                        "Legacy",
                        "",
                        "2026-12-01T00:00:00Z",
                        r#"["file:///tmp"]"#,
                        "new-2",
                        1,
                        0,
                        "CASCADE_RUN_STATUS_RUNNING",
                    ],
                )
                .unwrap();
        }
        std::fs::rename(&replacement, &profile.detect.db).unwrap();
        assert_eq!(
            agy_subagent_counts(
                &profile.detect.db,
                "new-2",
                std::time::Duration::from_secs(60),
            ),
            (1, 1),
            "replaced DB file (new inode) and legacy schema without group_id"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_rejects_flag_like_id() {
        assert!(delete_session("--all").is_err());
    }

    #[test]
    fn parses_deduplicates_and_caches_agy_models() {
        let sample = "\
Fetching available models...
gemini-4-neon-high\tGemini 4 Neon (High)
gemini-4-neon-medium\tGemini 4 Neon (Medium)
gemini-4-carbon-low\tGemini 4 Carbon (Low)
gemini-pro-orchestrator-neon\tOrchestrator (Neon)
gemini-3.8-flash-low\tGemini 3.8 Flash (Low)
claude-opus-5-5-high\tClaude Opus 5.5 (High)
";
        let models = parse_agy_models(sample);
        assert_eq!(
            models,
            vec![
                AgyModel {
                    id: "gemini-4-neon".into(),
                    label: "Neon".into(),
                    efforts: vec!["medium".into(), "high".into()],
                },
                AgyModel {
                    id: "gemini-4-carbon".into(),
                    label: "Carbon".into(),
                    efforts: vec!["low".into()],
                },
                AgyModel {
                    id: "gemini-pro-orchestrator-neon".into(),
                    label: "Orchestrator (Neon)".into(),
                    efforts: vec![],
                },
                AgyModel {
                    id: "gemini-3.8-flash".into(),
                    label: "Flash".into(),
                    efforts: vec!["low".into()],
                },
                AgyModel {
                    id: "claude-opus-5-5".into(),
                    label: "Opus 5.5".into(),
                    efforts: vec!["high".into()],
                },
            ]
        );

        let cache_path =
            std::env::temp_dir().join(format!("pa-agy-models-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&cache_path);
        assert!(agy_models_stale(
            &cache_path,
            std::time::Duration::from_secs(60)
        ));
        assert!(load_cached_agy_models(&cache_path).is_none());

        // Legacy display-name IDs ("Gemini 4 Neon") and older cache versions are treated as stale.
        let legacy = AgyModelCache {
            version: AGY_MODEL_CACHE_VERSION,
            updated_at: crate::time::unix_now(),
            models: vec![AgyModel {
                id: "Gemini 4 Neon".into(),
                label: "Neon".into(),
                efforts: vec![],
            }],
        };
        crate::paths::atomic_write(&cache_path, &serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(agy_models_stale(
            &cache_path,
            std::time::Duration::from_secs(3600)
        ));
        assert!(load_cached_agy_models(&cache_path).is_none());

        let old_ver = AgyModelCache {
            version: 0,
            updated_at: crate::time::unix_now(),
            models: models.clone(),
        };
        crate::paths::atomic_write(&cache_path, &serde_json::to_vec(&old_ver).unwrap()).unwrap();
        assert!(agy_models_stale(
            &cache_path,
            std::time::Duration::from_secs(3600)
        ));

        let cache = AgyModelCache {
            version: AGY_MODEL_CACHE_VERSION,
            updated_at: crate::time::unix_now(),
            models: models.clone(),
        };
        crate::paths::atomic_write(&cache_path, &serde_json::to_vec(&cache).unwrap()).unwrap();
        assert!(!agy_models_stale(
            &cache_path,
            std::time::Duration::from_secs(3600)
        ));
        assert_eq!(load_cached_agy_models(&cache_path), Some(models));
        let _ = std::fs::remove_file(&cache_path);
    }

    #[test]
    fn discovers_custom_agents_from_user_and_project_dirs() {
        let root = std::env::temp_dir().join(format!("pa-agy-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let user = root.join("user");
        let proj = root.join("proj");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(user.join("reviewer.md"), "# reviewer").unwrap();
        std::fs::write(user.join(".hidden.md"), "ignore").unwrap();
        std::fs::write(user.join("notes.txt"), "ignore").unwrap();
        std::fs::write(proj.join("architect.md"), "# architect").unwrap();
        std::fs::write(proj.join("reviewer.md"), "# override").unwrap();

        assert_eq!(
            agy_custom_agents_in(&user, Some(&proj)),
            vec!["architect".to_string(), "reviewer".to_string()]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn swarm_workers_by_group_id_appear_in_agy_subagents() {
        let dir = std::env::temp_dir().join(format!("pa-agy-swarm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                last_modified_time TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0,
                group_id TEXT NOT NULL DEFAULT ''
            );
            INSERT INTO conversation_summaries VALUES
                ('coord', 'Swarm task', '', '2026-11-30 10:00:00+00:00', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'coordinator', '', 0, 0, 'grp-1'),
                ('w1', 'Fix parser', '', '2026-11-30 10:01:00+00:00', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'backend', '', 0, 0, 'grp-1'),
                ('w2', 'Write tests', '', '2026-11-30 10:02:00+00:00', '[]', 'CASCADE_RUN_STATUS_IDLE', 'qa', 'coord', 1, 0, 'grp-1');
            ALTER TABLE conversation_summaries ADD COLUMN not_fully_idle NUMERIC NOT NULL DEFAULT 0;",
        )
        .unwrap();
        drop(conn);

        let subs = agy_subagents(&db.to_string_lossy(), "coord");
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].id, "w1");
        assert_eq!(subs[0].agent_name, "backend");
        assert!(subs[0].is_swarm);
        assert_eq!(subs[1].id, "w2");
        assert_eq!(subs[1].agent_name, "qa");
        assert!(subs[1].is_swarm);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn recursive_subagents_terminate_on_cycles_without_duplicates() {
        let dir = std::env::temp_dir().join(format!("pa-agy-cycle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                last_modified_time TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0,
                group_id TEXT NOT NULL DEFAULT ''
            );
            INSERT INTO conversation_summaries VALUES
                ('root', 'Root', '', '2026-11-30 10:00:00+00:00', '[]', 'CASCADE_RUN_STATUS_RUNNING', '', 'b', 0, 0, ''),
                ('a', 'Child A', '', '2026-11-30 10:01:00+00:00', '[]', 'CASCADE_RUN_STATUS_RUNNING', '', 'root', 1, 0, ''),
                ('b', 'Child B', '', '2026-11-30 10:02:00+00:00', '[]', 'CASCADE_RUN_STATUS_IDLE', '', 'a', 2, 0, ''),
                ('self-loop', 'Self', '', '2026-11-30 10:03:00+00:00', '[]', 'CASCADE_RUN_STATUS_IDLE', '', 'self-loop', 0, 0, '');",
        )
        .unwrap();
        drop(conn);

        let db_str = db.to_string_lossy();
        let subs = agy_subagents(&db_str, "root");
        let ids: Vec<&str> = subs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"]);
        assert_eq!(
            agy_subagent_counts(&db_str, "root", std::time::Duration::from_secs(60)),
            (2, 1)
        );
        // A node pointing only to itself must not include itself as its own subagent.
        assert!(agy_subagents(&db_str, "self-loop").is_empty());
        assert_eq!(
            agy_subagent_counts(&db_str, "self-loop", std::time::Duration::from_secs(60)),
            (0, 0)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn swarm_worker_child_without_group_id_is_included_recursively() {
        let dir = std::env::temp_dir().join(format!("pa-agy-swarm-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                last_modified_time TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0,
                group_id TEXT NOT NULL DEFAULT ''
            );
            INSERT INTO conversation_summaries VALUES
                ('coord', 'Swarm task', '', '2026-11-30 10:00:00+00:00', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'coordinator', '', 0, 0, 'grp-1'),
                ('w1', 'Worker 1', '', '2026-11-30 10:01:00+00:00', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'backend', '', 0, 0, 'grp-1'),
                ('helper', 'Worker helper', '', '2026-11-30 10:02:00+00:00', '[]', 'CASCADE_RUN_STATUS_IDLE', '', 'w1', 1, 0, ''),
                ('dead-helper', 'Killed helper', '', '2026-11-30 10:03:00+00:00', '[]', 'CASCADE_RUN_STATUS_RUNNING', '', 'w1', 1, 1, '');
            ALTER TABLE conversation_summaries ADD COLUMN not_fully_idle NUMERIC NOT NULL DEFAULT 0;",
        )
        .unwrap();

        let db_str = db.to_string_lossy();
        let subs = agy_subagents(&db_str, "coord");
        let ids: Vec<&str> = subs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["w1", "helper"]);
        assert!(subs[0].is_swarm);
        assert!(!subs[1].is_swarm);
        assert_eq!(
            agy_subagent_counts(&db_str, "coord", std::time::Duration::from_secs(60)),
            (2, 1),
            "the idle helper is finished"
        );
        // w1 ends its own turn but waits for the helper it started: both are at work.
        conn.execute_batch(
            "UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_IDLE', not_fully_idle = 1
                 WHERE conversation_id = 'w1';
             UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_RUNNING'
                 WHERE conversation_id = 'helper';",
        )
        .unwrap();
        assert_eq!(
            agy_subagent_counts(&db_str, "coord", std::time::Duration::from_secs(60)),
            (2, 2)
        );
        // Same without a group: the parent-only query.
        conn.execute_batch(
            "UPDATE conversation_summaries SET group_id = '' WHERE conversation_id = 'w1';
             UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_IDLE', not_fully_idle = 1
                 WHERE conversation_id = 'helper';",
        )
        .unwrap();
        assert_eq!(
            agy_subagent_counts(&db_str, "w1", std::time::Duration::from_secs(60)),
            (1, 1)
        );
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn agy_move_helpers_vacuum_db_and_rewrite_summary_workspace_uri() {
        let dir = std::env::temp_dir().join(format!("pa-agy-move-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Source conversation DB in WAL mode -> VACUUM INTO must fold WAL cleanly.
        let src_conv = dir.join("src.db");
        let dst_conv = dir.join("dst.db");
        let conn = rusqlite::Connection::open(&src_conv).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE steps (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO steps VALUES (1, 'hello');",
        )
        .unwrap();
        drop(conn);
        agy_snapshot_db(&src_conv, &dst_conv).unwrap();
        let verify = rusqlite::Connection::open(&dst_conv).unwrap();
        let body: String = verify
            .query_row("SELECT body FROM steps WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(body, "hello");
        drop(verify);

        // Summary export + import rewrites workspace_uris to target cwd.
        let src_sum = dir.join("src_sum.db");
        let dst_sum = dir.join("dst_sum.db");
        let ddl = "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT '',
            preview TEXT NOT NULL DEFAULT '',
            step_count INTEGER NOT NULL DEFAULT 0,
            last_modified_time TEXT NOT NULL DEFAULT '',
            workspace_uris TEXT NOT NULL DEFAULT '[]',
            status TEXT NOT NULL DEFAULT '',
            source TEXT NOT NULL DEFAULT '',
            agent_name TEXT NOT NULL DEFAULT '',
            last_user_input_time TEXT NOT NULL DEFAULT '',
            last_user_input_step_index INTEGER NOT NULL DEFAULT -1
        );";
        let sconn = rusqlite::Connection::open(&src_sum).unwrap();
        sconn.execute_batch(ddl).unwrap();
        sconn
            .execute(
                "INSERT INTO conversation_summaries \
                 (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, status) \
                 VALUES ('c1', 'Move me', 'first', 5, '2026-11-30T10:00:00Z', '[\"file:///old/wd\"]', 'CASCADE_RUN_STATUS_IDLE')",
                [],
            )
            .unwrap();
        drop(sconn);

        let dconn = rusqlite::Connection::open(&dst_sum).unwrap();
        dconn.execute_batch(ddl).unwrap();
        drop(dconn);

        let exported = agy_export_summary(&src_sum, "c1").unwrap();
        agy_import_summary(&dst_sum, "c1", "/new/my project", &exported);

        let dconn = rusqlite::Connection::open(&dst_sum).unwrap();
        let (title, uris): (String, String) = dconn
            .query_row(
                "SELECT title, workspace_uris FROM conversation_summaries WHERE conversation_id = 'c1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(title, "Move me");
        assert_eq!(uris, r#"["file:///new/my%20project"]"#);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn count_agy_turns_counts_non_empty_user_inputs() {
        let dir = std::env::temp_dir().join(format!("pa-agy-turns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("transcript.jsonl");
        let data = concat!(
            r#"{"type":"USER_INPUT","content":"<USER_REQUEST>\nhello\n</USER_REQUEST>"}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","output_tokens":10}"#,
            "\n",
            r#"{"type":"USER_INPUT","content":"   "}"#,
            "\n",
            r#"{"type":"USER_INPUT","content":"follow up"}"#,
            "\n",
        );
        std::fs::write(&file, data).unwrap();
        assert_eq!(count_agy_turns(&file), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sql_workdir_patterns_and_canonical_match_handle_spaces_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("pa-agy-sql-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("my project");
        let link = dir.join("proj-link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let norm = normalize_path(link.to_str().unwrap());
        let pats = sql_workdir_patterns(&norm);
        assert!(pats.iter().any(|p| p.contains("proj-link")));
        // `%20` is escaped for SQLite `LIKE ... ESCAPE '\'` so it matches literal `%20`.
        assert!(pats.iter().any(|p| p.contains(r"my\%20project")));
        let encoded_uri = format!(
            r#"["file://{}"]"#,
            real.to_str().unwrap().replace(' ', "%20")
        );
        assert!(matches_workdir(&encoded_uri, &norm));
        // Prove the generated SQL LIKE clause actually matches the percent-encoded URI in SQLite
        // and rejects unrelated substrings where `%` would otherwise act as a wildcard.
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute(
            "CREATE TABLE conversation_summaries (workspace_uris TEXT)",
            [],
        )
        .unwrap();
        let decoy_uri = format!(
            r#"["file://{}"]"#,
            real.to_str().unwrap().replace(' ', "XYZ")
        );
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1), (?2)",
            rusqlite::params![encoded_uri, decoy_uri],
        )
        .unwrap();
        let q = workdir_filter_sql(
            "SELECT workspace_uris FROM conversation_summaries WHERE 1=1",
            &pats,
            "",
        );
        let mut stmt = conn.prepare(&q).unwrap();
        let matched: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(pats.iter()), |r| r.get(0))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(matched, vec![encoded_uri]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_id_from_open_file_matches_presence_and_db_only() {
        let presence = Path::new("/data/presence");
        let convs = Path::new("/data/conversations");
        let id = "f725ffbe-6242-4859-9558-28d5e8747a38";
        assert_eq!(
            agy_id_from_open_file(&presence.join(format!("{id}.lock")), presence, convs),
            Some((true, id.to_string()))
        );
        assert_eq!(
            agy_id_from_open_file(&convs.join(format!("{id}.db")), presence, convs),
            Some((false, id.to_string()))
        );
        for rejected in [
            convs.join(format!("{id}.db-wal")),
            convs.join(format!("{id}.db-shm")),
            presence.join(".hidden.lock"),
            presence.join("sub/nested.lock"),
            convs.join("a.b.db"),
            PathBuf::from("/other/presence/abc.lock"),
            presence.join(".lock"),
        ] {
            assert_eq!(
                agy_id_from_open_file(&rejected, presence, convs),
                None,
                "should reject {}",
                rejected.display()
            );
        }
    }

    #[test]
    fn agy_session_id_for_pid_reads_presence_lock() {
        if !protoagent_sys::HAS_PROCFS {
            return;
        }
        let Some(sid) = protoagent_sys::live_sid(std::process::id() as i32) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("pa-agy-pid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let presence = dir.join("presence");
        std::fs::create_dir_all(&presence).unwrap();
        let id = "f725ffbe-6242-4859-9558-28d5e8747a38";
        let lock_path = presence.join(format!("{id}.lock"));
        std::fs::write(&lock_path, b"").unwrap();
        let file = std::fs::File::open(&lock_path).unwrap();
        let got = agy_session_id_for_pid(sid, &dir);
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got.as_deref(), Some(id));
    }
}
