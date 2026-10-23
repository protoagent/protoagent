use anyhow::Result;
use std::path::PathBuf;

use crate::paths;
use crate::profiles::Profile;

/// Снимок состояния хранилища агента до запуска — чтобы найти НОВЫЙ session id.
#[derive(Debug, Clone, Default)]
pub struct Marker {
    pub kind: String,
    pub path: String,
    pub time: i64,
}

fn claude_dir(workdir: &str) -> PathBuf {
    paths::claude_projects_dir().join(paths::claude_encode_path(workdir))
}

fn latest_jsonl(dir: &PathBuf) -> Option<(String, i64)> {
    let mut best: Option<(String, i64)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let mt = e.metadata().ok()?.modified().ok()?;
        let t = mt.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i64;
        if best.as_ref().map(|(_, bt)| t > *bt).unwrap_or(true) {
            best = Some((p.to_string_lossy().to_string(), t));
        }
    }
    best
}

pub fn snapshot(profile: &Profile, workdir: &str) -> Marker {
    match profile.detect.kind.as_str() {
        "file-glob" => {
            let dir = claude_dir_for(profile, workdir);
            match latest_jsonl(&dir) {
                Some((path, t)) => Marker {
                    kind: "file".into(),
                    path,
                    time: t,
                },
                None => Marker {
                    kind: "file".into(),
                    path: String::new(),
                    time: 0,
                },
            }
        }
        "sqlite" => {
            let db = paths::opencode_db_path();
            let mut m = Marker {
                kind: "sqlite".into(),
                path: db.to_string_lossy().to_string(),
                time: 0,
            };
            if let Ok(conn) = rusqlite::Connection::open_with_flags(
                &db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            ) {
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
        _ => Marker::default(),
    }
}

fn claude_dir_for(profile: &Profile, workdir: &str) -> PathBuf {
    if profile.detect.dir.is_empty() {
        return claude_dir(workdir);
    }
    let d = profile
        .detect
        .dir
        .replace("{dir_dash}", &paths::claude_encode_path(workdir));
    PathBuf::from(d)
}

/// Поиск нового session id после запуска.Poll с таймаутом.
pub fn discover(
    profile: &Profile,
    workdir: &str,
    before: &Marker,
    timeout: std::time::Duration,
) -> Result<String> {
    let dbg = std::env::var("PROTOAGENT_DEBUG").is_ok();
    if dbg {
        eprintln!(
            "[discover] kind={} marker={:?} workdir={}",
            profile.detect.kind, before, workdir
        );
    }
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(id) = probe(profile, workdir, before)? {
            if dbg {
                eprintln!("[discover] FOUND {id}");
            }
            return Ok(id);
        }
        if dbg {
            let dir = if profile.detect.kind == "file-glob" {
                claude_dir_for(profile, workdir)
                    .to_string_lossy()
                    .to_string()
            } else {
                before.path.clone()
            };
            eprintln!("[discover] miss, dir={dir}");
        }
        if std::time::Instant::now() > deadline {
            anyhow::bail!("timed out waiting for {} session id", profile.name);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

fn probe(profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
    match profile.detect.kind.as_str() {
        "file-glob" => {
            let dir = claude_dir_for(profile, workdir);
            let mut found: Vec<String> = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                        continue;
                    }
                    let mt = match e.metadata().ok().and_then(|m| m.modified().ok()) {
                        Some(m) => m
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos() as i64)
                            .unwrap_or(0),
                        None => continue,
                    };
                    let name = p.to_string_lossy().to_string();
                    if mt > before.time {
                        found.push(name);
                    }
                }
            }
            found.sort();
            Ok(found.last().map(|p| {
                std::path::Path::new(p)
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            }))
        }
        "sqlite" => {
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
        _ => Ok(None),
    }
}
