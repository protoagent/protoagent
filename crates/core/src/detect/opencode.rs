//! OpenCode conversation store: SQLite `opencode.db` queries and archival.

use anyhow::Result;
use std::path::PathBuf;

use super::{AgentSession, Marker};

pub(super) fn session_exists(db: &str, session_id: &str) -> bool {
    rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| {
            c.query_row("SELECT 1 FROM session WHERE id = ?1", [session_id], |_| {
                Ok(())
            })
        })
        .is_ok()
}

pub(super) fn snapshot(db_path: &str, workdir: &str) -> Marker {
    let db = PathBuf::from(db_path);
    let mut m = Marker {
        kind: "sqlite".into(),
        path: db.to_string_lossy().to_string(),
        time: 0,
        known: Vec::new(),
    };
    if let Ok(conn) =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    {
        let _ = conn.execute_batch("PRAGMA busy_timeout=5000");
        if let Ok(t) = conn.query_row(
            "SELECT COALESCE(MAX(time_created),0) FROM session WHERE directory = ?1",
            [workdir],
            |r| r.get::<_, i64>(0),
        ) {
            m.time = t;
        }
    }
    m
}

pub(super) fn probe(workdir: &str, before: &Marker) -> Result<Option<String>> {
    if before.kind != "sqlite" {
        return Ok(None);
    }
    let db = PathBuf::from(&before.path);
    let conn = match rusqlite::Connection::open_with_flags(
        &db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        Ok(c) => c,
        Err(_) => return Ok(None),
    };
    let _ = conn.execute_batch("PRAGMA busy_timeout=5000");
    let id: Option<String> = conn
        .query_row(
            "SELECT id FROM session WHERE directory = ?1 AND time_created > ?2 ORDER BY time_created DESC LIMIT 1",
            rusqlite::params![workdir, before.time],
            |r| r.get(0),
        )
        .ok();
    Ok(id)
}

pub(super) fn list_sessions(db: &str, workdir: &str) -> Vec<AgentSession> {
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Vec::new();
    };
    let _ = conn.execute_batch("PRAGMA busy_timeout=2000");
    // child (subagent) and archived sessions are not user conversations
    let q = "SELECT id, COALESCE(title, ''), time_updated FROM session \
             WHERE directory = ?1 AND parent_id IS NULL AND time_archived IS NULL";
    let Ok(mut stmt) = conn.prepare(q) else {
        return Vec::new();
    };
    let rows = stmt.query_map([workdir], |r| {
        Ok(AgentSession {
            id: r.get(0)?,
            title: r.get(1)?,
            updated: r.get::<_, i64>(2)? / 1000,
            turns: 0,
            busy: false,
            live_in: None,
        })
    });
    rows.map(|it| it.flatten().collect()).unwrap_or_default()
}

pub(super) fn delete_session(db: &str, workdir: &str, id: &str) -> Result<()> {
    let conn = rusqlite::Connection::open(db)?;
    conn.execute_batch("PRAGMA busy_timeout=2000")?;
    let n = conn.execute(
        "UPDATE session SET time_archived = ?1 WHERE id = ?2 AND directory = ?3",
        rusqlite::params![crate::time::unix_now() as i64 * 1000, id, workdir],
    )?;
    anyhow::ensure!(n == 1, "no opencode session {id} in {workdir}");
    Ok(())
}

pub(super) fn session_titles(db: &str, sessions: &[(&str, &str)]) -> Vec<(String, String)> {
    if sessions.is_empty() {
        return Vec::new();
    }
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Vec::new();
    };
    let _ = conn.execute_batch("PRAGMA busy_timeout=2000");
    let marks = vec!["?"; sessions.len()].join(",");
    let q = format!("SELECT id, COALESCE(title, '') FROM session WHERE id IN ({marks})");
    let Ok(mut stmt) = conn.prepare(&q) else {
        return Vec::new();
    };
    let rows = stmt.query_map(
        rusqlite::params_from_iter(sessions.iter().map(|&(_, id)| id)),
        |r| Ok((r.get(0)?, r.get(1)?)),
    );
    rows.map(|it| it.flatten().collect()).unwrap_or_default()
}
