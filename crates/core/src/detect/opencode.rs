//! OpenCode conversation store: SQLite `opencode.db` queries and archival.

use anyhow::Result;
use std::path::PathBuf;

use super::{AgentSession, Marker};

fn db_inode(db: &str) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(db).ok().map(|m| m.ino())
}

fn open_ro(db: &str) -> Option<rusqlite::Connection> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    let _ = conn.execute_batch("PRAGMA busy_timeout=2000");
    Some(conn)
}

fn with_cached_ro_conn<T>(
    db: &str,
    f: impl Fn(&rusqlite::Connection) -> Result<T, rusqlite::Error>,
) -> Option<T> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    const MAX_CONNS: usize = 16;
    type ConnMap = HashMap<String, (u64, rusqlite::Connection)>;
    static RO_CONNS: OnceLock<Mutex<ConnMap>> = OnceLock::new();

    let ino = db_inode(db)?;
    let mutex = RO_CONNS.get_or_init(|| Mutex::new(HashMap::new()));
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

pub(crate) fn session_exists(db: &str, session_id: &str) -> bool {
    use rusqlite::OptionalExtension;
    with_cached_ro_conn(db, |c| {
        c.query_row("SELECT 1 FROM session WHERE id = ?1", [session_id], |_| {
            Ok(())
        })
        .optional()
    })
    .flatten()
    .is_some()
}

pub(crate) fn snapshot(db_path: &str, workdir: &str) -> Marker {
    let db = PathBuf::from(db_path);
    let time = with_cached_ro_conn(db_path, |conn| {
        conn.query_row(
            "SELECT COALESCE(MAX(time_created),0) FROM session WHERE directory = ?1",
            [workdir],
            |r| r.get::<_, i64>(0),
        )
    })
    .unwrap_or(0);
    Marker::Sqlite {
        db_path: db.to_string_lossy().to_string(),
        time,
    }
}

pub(crate) fn probe(workdir: &str, before: &Marker) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    let Marker::Sqlite { db_path, time } = before else {
        return Ok(None);
    };
    let id = with_cached_ro_conn(db_path, |conn| {
        conn.query_row(
            "SELECT id FROM session WHERE directory = ?1 AND time_created > ?2 ORDER BY time_created DESC LIMIT 1",
            rusqlite::params![workdir, time],
            |r| r.get(0),
        )
        .optional()
    })
    .flatten();
    Ok(id)
}

pub(crate) fn list_sessions(db: &str, workdir: &str) -> Vec<AgentSession> {
    with_cached_ro_conn(db, |conn| {
        // child (subagent) and archived sessions are not user conversations
        let q = "SELECT id, COALESCE(title, ''), time_updated FROM session \
                 WHERE directory = ?1 AND parent_id IS NULL AND time_archived IS NULL";
        let mut stmt = conn.prepare(q)?;
        let rows = stmt.query_map([workdir], |r| {
            Ok(AgentSession {
                id: r.get(0)?,
                title: r.get(1)?,
                updated: r.get::<_, i64>(2)? / 1000,
                turns: 0,
                busy: false,
                live_in: None,
            })
        })?;
        Ok(rows.flatten().collect())
    })
    .unwrap_or_default()
}

pub(crate) fn delete_session(db: &str, workdir: &str, id: &str) -> Result<()> {
    let conn = rusqlite::Connection::open(db)?;
    conn.execute_batch("PRAGMA busy_timeout=2000")?;
    let n = conn.execute(
        "UPDATE session SET time_archived = ?1 WHERE id = ?2 AND directory = ?3",
        rusqlite::params![crate::time::unix_now() as i64 * 1000, id, workdir],
    )?;
    anyhow::ensure!(n == 1, "no opencode session {id} in {workdir}");
    Ok(())
}

pub(crate) fn session_titles(db: &str, sessions: &[(&str, &str)]) -> Vec<(String, String)> {
    if sessions.is_empty() {
        return Vec::new();
    }
    let marks = vec!["?"; sessions.len()].join(",");
    let q = format!("SELECT id, COALESCE(title, '') FROM session WHERE id IN ({marks})");
    with_cached_ro_conn(db, |conn| {
        let mut stmt = conn.prepare(&q)?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(sessions.iter().map(|&(_, id)| id)),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(rows.flatten().collect())
    })
    .unwrap_or_default()
}
