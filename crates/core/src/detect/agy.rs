//! Antigravity CLI (`agy`) conversation store: `conversation_summaries.db` queries and cleanup.
//!
//! `conversation_summaries.db` is an internal SQLite index in WAL mode. All reads open it
//! read-only with a busy timeout and degrade to empty results on schema drift or missing files.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use super::{live_sessions, AgentSession, Marker};

/// One child (subagent) conversation of an `agy` session from `conversation_summaries.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgySubagent {
    pub id: String,
    pub title: String,
    pub status: String,
    pub updated: i64,
}

/// Child (subagent) conversations of `parent_id` in `conversation_summaries.db`, oldest first.
pub fn agy_subagents(db: &str, parent_id: &str) -> Vec<AgySubagent> {
    if parent_id.is_empty() {
        return Vec::new();
    }
    let Some(conn) = open_ro(db) else {
        return Vec::new();
    };
    let q = "SELECT conversation_id, title, preview, status, last_modified_time \
             FROM conversation_summaries \
             WHERE parent_conversation_id = ?1 AND killed = 0 \
             ORDER BY last_modified_time ASC";
    let Ok(mut stmt) = conn.prepare(q) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([parent_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .map(|(id, title, preview, status, ts)| AgySubagent {
            id,
            title: pick_title(&title, &preview),
            status,
            updated: crate::time::secs(&ts).unwrap_or(0),
        })
        .collect()
}

/// `(total, active)` subagent count for `parent_id` in `conversation_summaries.db`.
pub fn agy_subagent_counts(
    db: &str,
    parent_id: &str,
    active_within: std::time::Duration,
) -> (u64, u64) {
    let subs = agy_subagents(db, parent_id);
    let now = crate::time::unix_now() as i64;
    let window = active_within.as_secs() as i64;
    let active = subs
        .iter()
        .filter(|s| s.status == "CASCADE_RUN_STATUS_RUNNING" || now - s.updated <= window)
        .count() as u64;
    (subs.len() as u64, active)
}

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

fn open_ro(db: &str) -> Option<rusqlite::Connection> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    let _ = conn.execute_batch("PRAGMA busy_timeout=2000");
    Some(conn)
}

/// Checks whether a session exists either in `conversation_summaries.db` or as a per-conversation
/// database `conversations/<id>.db` next to it.
pub(super) fn session_exists(db: &str, session_id: &str) -> bool {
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

pub(super) fn snapshot(db_path: &str, workdir: &str) -> Marker {
    let mut m = Marker {
        kind: "agy".into(),
        path: db_path.to_string(),
        time: 0,
        known: Vec::new(),
    };
    let Some(conn) = open_ro(db_path) else {
        return m;
    };
    let q = "SELECT conversation_id, last_modified_time, workspace_uris \
             FROM conversation_summaries \
             WHERE parent_conversation_id = '' AND nesting_depth = 0 AND killed = 0";
    let Ok(mut stmt) = conn.prepare(q) else {
        return m;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) else {
        return m;
    };
    let norm_wd = normalize_path(workdir);
    for (id, ts, uris) in rows.flatten() {
        if matches_workdir(&uris, &norm_wd) {
            if let Some(secs) = crate::time::secs(&ts) {
                m.time = m.time.max(secs);
            }
            m.known.push(id);
        }
    }
    m
}

pub(super) fn probe(workdir: &str, before: &Marker) -> Result<Option<String>> {
    if before.kind != "agy" {
        return Ok(None);
    }
    let Some(conn) = open_ro(&before.path) else {
        return Ok(None);
    };
    let q = "SELECT conversation_id, last_modified_time, workspace_uris \
             FROM conversation_summaries \
             WHERE parent_conversation_id = '' AND nesting_depth = 0 AND killed = 0 \
             ORDER BY last_modified_time DESC";
    let Ok(mut stmt) = conn.prepare(q) else {
        return Ok(None);
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) else {
        return Ok(None);
    };
    let norm_wd = normalize_path(workdir);
    let live = live_sessions();
    let newest = rows
        .flatten()
        .filter(|(id, _, uris)| {
            !before.known.iter().any(|k| k == id)
                && matches_workdir(uris, &norm_wd)
                && live.get(id).is_none_or(|h| h == "protoagent")
        })
        .max_by_key(|(_, ts, _)| crate::time::secs(ts).unwrap_or(0));
    Ok(newest.map(|(id, _, _)| id))
}

pub(super) fn list_sessions(db: &str, workdir: &str) -> Vec<AgentSession> {
    let Some(conn) = open_ro(db) else {
        return Vec::new();
    };
    let q = "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, status \
             FROM conversation_summaries \
             WHERE parent_conversation_id = '' AND nesting_depth = 0 AND killed = 0";
    let Ok(mut stmt) = conn.prepare(q) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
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
    let norm_wd = normalize_path(workdir);
    let now = crate::time::unix_now() as i64;
    rows.flatten()
        .filter(|(_, _, _, _, uris, _)| matches_workdir(uris, &norm_wd))
        .map(|(id, title, preview, ts, _, status)| {
            let updated = crate::time::secs(&ts).unwrap_or(0);
            let title = pick_title(&title, &preview);
            let busy = status == "CASCADE_RUN_STATUS_RUNNING" || (now - updated < 60);
            AgentSession {
                id,
                title,
                updated,
                busy,
                live_in: None,
            }
        })
        .collect()
}

pub(super) fn session_titles(db: &str, sessions: &[(&str, &str)]) -> Vec<(String, String)> {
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

/// Removes an `agy` conversation via `agy conversations clean --yes <id>` (using `spawn_own` so
/// the daemon's subreaper does not race with its exit).
pub(super) fn delete_session(id: &str) -> Result<()> {
    anyhow::ensure!(!id.starts_with('-'), "bad conversation id {id:?}");
    let mut cmd = std::process::Command::new("agy");
    cmd.args(["conversations", "clean", "--yes", id]);
    let out = protoagent_sys::output(&mut cmd).context("running agy conversations clean")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("agy conversations clean failed: {}", stderr.trim());
    }
    Ok(())
}

fn pick_title(title: &str, preview: &str) -> String {
    let t = title.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    let p = preview.trim();
    p.lines().next().unwrap_or(p).trim().to_string()
}

struct NormPath {
    raw: String,
    canon: Option<PathBuf>,
}

fn normalize_path(p: &str) -> NormPath {
    let raw = trim_trailing_slash(p).to_string();
    let canon = std::fs::canonicalize(p).ok();
    NormPath { raw, canon }
}

fn trim_trailing_slash(p: &str) -> &str {
    if p == "/" {
        p
    } else {
        p.trim_end_matches('/')
    }
}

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
            if let Ok(canon_uri) = std::fs::canonicalize(trimmed) {
                return canon_uri == *canon_wd;
            }
        }
        false
    })
}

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

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect;
    use crate::profiles::{DetectKind, Profile};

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
        assert_eq!(before.known, vec!["old-1"]);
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
        let subs = agy_subagents(&profile.detect.db, "new-2");
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].id, "sub-2");
        assert_eq!(subs[1].id, "sub-3");
        let (total, active) = agy_subagent_counts(
            &profile.detect.db,
            "new-2",
            std::time::Duration::from_secs(60),
        );
        assert_eq!(total, 2);
        assert_eq!(active, 1);
        assert_eq!(
            agy_summary_text(&profile.detect.db, "old-1").as_deref(),
            Some("Old chat")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_rejects_flag_like_id() {
        assert!(delete_session("--all").is_err());
    }
}
