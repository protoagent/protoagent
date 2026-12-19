//! OpenAI Codex CLI conversation store: `<dir>/YYYY/MM/DD/rollout-<ts>-<id>.jsonl` files,
//! session discovery, history listing, titles, turn counts and cleanup.

use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::{live_sessions, AgentSession, Marker};
use crate::paths;
use crate::profiles::Profile;

/// An entry `rollout_meta` has not been asked for in this long is dropped when another one is
/// added, matching `claude.rs` (`TITLE_IDLE`).
const META_IDLE: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone)]
struct RolloutMeta {
    id: Option<String>,
    cwd: Option<String>,
    canon_cwd: Option<PathBuf>,
    is_subagent: bool,
    title: Option<String>,
    turns: u32,
}

pub(super) fn dir_for(profile: &Profile) -> PathBuf {
    if profile.detect.dir.is_empty() {
        paths::codex_sessions_dir()
    } else {
        PathBuf::from(&profile.detect.dir)
    }
}

#[cfg(test)]
fn rollout_walks() -> &'static Mutex<Option<HashMap<PathBuf, usize>>> {
    static WALKS: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);
    &WALKS
}

#[cfg(test)]
pub(crate) fn rollout_walk_count(root: &Path) -> usize {
    rollout_walks()
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(root).copied())
        .unwrap_or(0)
}

/// Collects `(path, mtime_ns, size)` for all `.jsonl` files under `root` (up to depth 4,
/// matching `YYYY/MM/DD/rollout-*.jsonl` as well as flat test layouts).
fn rollout_files(root: &Path) -> Vec<(PathBuf, i64, u64)> {
    #[cfg(test)]
    {
        *rollout_walks()
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .entry(root.to_path_buf())
            .or_default() += 1;
    }
    let mut out = Vec::new();
    collect_jsonl(root, 0, &mut out);
    out
}

fn file_stamp(path: &Path) -> Option<(i64, u64)> {
    let md = std::fs::metadata(path).ok()?;
    let mt = md.modified().ok()?;
    let dur = mt.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_nanos() as i64, md.len()))
}

fn collect_jsonl(dir: &Path, depth: u8, out: &mut Vec<(PathBuf, i64, u64)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            collect_jsonl(&path, depth + 1, out);
        } else if ft.is_file() && path.extension().and_then(|x| x.to_str()) == Some("jsonl") {
            let Ok(md) = entry.metadata() else {
                continue;
            };
            let Ok(mt) = md.modified() else {
                continue;
            };
            let Ok(dur) = mt.duration_since(UNIX_EPOCH) else {
                continue;
            };
            out.push((path, dur.as_nanos() as i64, md.len()));
        }
    }
}

/// Compares a rollout's cached `(cwd, canon_cwd)` against a pre-normalized `(workdir, canon_workdir)`.
fn matches_workdir(meta: &RolloutMeta, norm_workdir: &str, canon_workdir: Option<&Path>) -> bool {
    let Some(cwd) = meta.cwd.as_deref() else {
        return false;
    };
    if cwd.trim_end_matches('/') == norm_workdir {
        return true;
    }
    matches!((meta.canon_cwd.as_deref(), canon_workdir), (Some(a), Some(b)) if a == b)
}

/// Cached `(mtime_ns, size)` → `RolloutMeta` for a rollout JSONL file.
fn rollout_meta(path: &Path, mtime_ns: i64, size: u64) -> RolloutMeta {
    type MetaCache = HashMap<PathBuf, (i64, u64, RolloutMeta, Instant)>;
    static CACHE: Mutex<Option<MetaCache>> = Mutex::new(None);
    if let Some((m, s, meta, used)) = CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .get_mut(path)
    {
        if *m == mtime_ns && *s == size {
            *used = Instant::now();
            return meta.clone();
        }
    }
    let meta = read_rollout_meta(path);
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if !cache.contains_key(path) {
        cache.retain(|_, e| e.3.elapsed() < META_IDLE);
    }
    cache.insert(
        path.to_path_buf(),
        (mtime_ns, size, meta.clone(), Instant::now()),
    );
    meta
}

fn read_rollout_meta(path: &Path) -> RolloutMeta {
    let Ok(f) = std::fs::File::open(path) else {
        return RolloutMeta {
            id: None,
            cwd: None,
            canon_cwd: None,
            is_subagent: false,
            title: None,
            turns: 0,
        };
    };
    let mut reader = BufReader::new(f);
    let mut line = String::new();
    let mut id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut is_subagent = false;
    let mut event_title: Option<String> = None;
    let mut response_title: Option<String> = None;
    let mut event_turns: u32 = 0;
    let mut response_turns: u32 = 0;

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Fast pre-filter: only parse lines that can carry session_meta or user messages.
        if !line.contains("\"session_meta\"")
            && !line.contains("\"user_message\"")
            && !line.contains("\"user\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("session_meta") => {
                let p = &v["payload"];
                if id.is_none() {
                    id = p["id"].as_str().filter(|s| !s.is_empty()).map(String::from);
                }
                if cwd.is_none() {
                    cwd = p["cwd"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                }
                if !p["source"]["subagent"].is_null() {
                    is_subagent = true;
                }
            }
            Some("event_msg") => {
                let p = &v["payload"];
                if p["type"].as_str() == Some("user_message") {
                    if let Some(msg) = p["message"].as_str().and_then(clean_prompt) {
                        event_turns = event_turns.saturating_add(1);
                        if event_title.is_none() {
                            event_title = Some(first_line(msg).to_string());
                        }
                    }
                }
            }
            Some("response_item") => {
                let p = &v["payload"];
                if p["type"].as_str() == Some("message") && p["role"].as_str() == Some("user") {
                    if let Some(msg) =
                        extract_response_user_text(&p["content"]).and_then(clean_prompt)
                    {
                        response_turns = response_turns.saturating_add(1);
                        if response_title.is_none() {
                            response_title = Some(first_line(msg).to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Prefer `event_msg` user_message when present (exact user turns without injected context);
    // fall back to `response_item` user messages.
    let (title, turns) = if event_turns > 0 {
        (event_title, event_turns)
    } else {
        (response_title, response_turns)
    };
    let canon_cwd = cwd.as_deref().and_then(|c| std::fs::canonicalize(c).ok());

    RolloutMeta {
        id,
        cwd,
        canon_cwd,
        is_subagent,
        title,
        turns,
    }
}

fn extract_response_user_text(content: &serde_json::Value) -> Option<&str> {
    if let Some(s) = content.as_str() {
        return Some(s);
    }
    let arr = content.as_array()?;
    for item in arr {
        if matches!(item["type"].as_str(), Some("input_text" | "text")) {
            if let Some(s) = item["text"].as_str() {
                if clean_prompt(s).is_some() {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// Strips whitespace and skips empty, XML-wrapped context blocks, or Codex-injected
/// `# AGENTS.md instructions for …` blocks.
pub(crate) fn clean_prompt(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('<')
        || trimmed.starts_with("# AGENTS.md instructions for ")
    {
        return None;
    }
    Some(trimmed)
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or(s).trim()
}

type IdPathCache = HashMap<(PathBuf, String), (PathBuf, Instant)>;

/// O(1) fast-path cache for `(root, session_id)` → rollout path so repeated UI polls do not
/// re-walk `~/.codex/sessions` for known sessions.
fn id_path_cache() -> &'static Mutex<Option<IdPathCache>> {
    static CACHE: Mutex<Option<IdPathCache>> = Mutex::new(None);
    &CACHE
}

fn cache_id_path(root: &Path, session_id: &str, path: &Path) {
    let mut guard = id_path_cache().lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    let key = (root.to_path_buf(), session_id.to_string());
    if !map.contains_key(&key) {
        map.retain(|_, (_, used)| used.elapsed() < META_IDLE);
    }
    map.insert(key, (path.to_path_buf(), Instant::now()));
}

/// Finds the rollout file matching `session_id` under `profile`'s Codex sessions directory.
pub fn codex_transcript(profile: &Profile, session_id: &str) -> Option<PathBuf> {
    codex_transcript_in(&profile.detect.dir, session_id)
}

/// Finds the rollout file matching `session_id` under `detect_dir` (empty = default Codex
/// sessions directory).
pub fn codex_transcript_in(detect_dir: &str, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() {
        return None;
    }
    let root = if detect_dir.is_empty() {
        paths::codex_sessions_dir()
    } else {
        PathBuf::from(detect_dir)
    };
    // O(1) cache hit if the file still exists on disk.
    {
        let mut guard = id_path_cache().lock().unwrap();
        if let Some(map) = guard.as_mut() {
            let key = (root.clone(), session_id.to_string());
            if let Some((cached, used)) = map.get_mut(&key) {
                if cached.is_file() {
                    *used = Instant::now();
                    return Some(cached.clone());
                }
                map.remove(&key);
            }
        }
    }

    // Single directory walk: check filename-matching candidates first, then the rest.
    let files = rollout_files(&root);
    let mut fallback = Vec::new();
    for (path, mtime_ns, size) in files {
        let name_matches = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(session_id));
        if name_matches {
            let meta = rollout_meta(&path, mtime_ns, size);
            if meta.id.as_deref() == Some(session_id) {
                cache_id_path(&root, session_id, &path);
                return Some(path);
            }
        } else {
            fallback.push((path, mtime_ns, size));
        }
    }
    for (path, mtime_ns, size) in fallback {
        let meta = rollout_meta(&path, mtime_ns, size);
        if meta.id.as_deref() == Some(session_id) {
            cache_id_path(&root, session_id, &path);
            return Some(path);
        }
    }
    None
}

pub(crate) fn session_exists(profile: &Profile, _workdir: &str, session_id: &str) -> bool {
    codex_transcript(profile, session_id).is_some()
}

pub(crate) fn snapshot(profile: &Profile, workdir: &str) -> Marker {
    let dir = dir_for(profile);
    let norm = workdir.trim_end_matches('/');
    let canon = std::fs::canonicalize(workdir).ok();
    let mut matching: Vec<(String, i64)> = Vec::new();
    for (path, mtime_ns, size) in rollout_files(&dir) {
        let meta = rollout_meta(&path, mtime_ns, size);
        if !meta.is_subagent && matches_workdir(&meta, norm, canon.as_deref()) {
            matching.push((path.to_string_lossy().into_owned(), mtime_ns));
        }
    }
    let (path, time) = matching
        .iter()
        .max_by_key(|(_, t)| *t)
        .cloned()
        .unwrap_or_default();
    let known = matching.into_iter().map(|(p, _)| p).collect();
    Marker::Codex { path, time, known }
}

pub(crate) fn probe(profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
    let Marker::Codex { known, .. } = before else {
        return Ok(None);
    };
    let dir = dir_for(profile);
    let norm = workdir.trim_end_matches('/');
    let canon = std::fs::canonicalize(workdir).ok();
    let known: HashSet<&str> = known.iter().map(String::as_str).collect();
    let live = live_sessions();
    let mut best: Option<(String, i64)> = None;

    for (path, mtime_ns, size) in rollout_files(&dir) {
        let path_str = path.to_string_lossy();
        if known.contains(path_str.as_ref()) {
            continue;
        }
        let meta = rollout_meta(&path, mtime_ns, size);
        let Some(id) = meta.id.as_deref() else {
            continue;
        };
        if known.contains(id) {
            continue;
        }
        if meta.is_subagent || !matches_workdir(&meta, norm, canon.as_deref()) {
            continue;
        }
        if !live.get(id).is_none_or(|h| h == "protoagent") {
            continue;
        }
        if best.as_ref().is_none_or(|(_, t)| mtime_ns > *t) {
            best = Some((id.to_string(), mtime_ns));
        }
    }

    Ok(best.map(|(id, _)| id))
}

type SessionIndexCache = HashMap<PathBuf, (i64, u64, HashMap<String, String>, Instant)>;

/// Reads `<codex_home>/session_index.jsonl` (sibling of `sessions/`) and returns
/// `thread_id -> thread_name` (last non-empty entry wins). Cached by `(mtime_ns, size)`.
fn session_index_names(sessions_dir: &Path) -> HashMap<String, String> {
    let Some(index_path) = sessions_dir.parent().map(|p| p.join("session_index.jsonl")) else {
        return HashMap::new();
    };
    let Ok(md) = std::fs::metadata(&index_path) else {
        return HashMap::new();
    };
    let Ok(mt) = md.modified() else {
        return HashMap::new();
    };
    let Ok(dur) = mt.duration_since(UNIX_EPOCH) else {
        return HashMap::new();
    };
    let mtime_ns = dur.as_nanos() as i64;
    let size = md.len();

    static CACHE: Mutex<Option<SessionIndexCache>> = Mutex::new(None);
    if let Some((m, s, names, used)) = CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .get_mut(&index_path)
    {
        if *m == mtime_ns && *s == size {
            *used = Instant::now();
            return names.clone();
        }
    }

    let names = read_session_index(&index_path);
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if !cache.contains_key(&index_path) {
        cache.retain(|_, e| e.3.elapsed() < META_IDLE);
    }
    cache.insert(index_path, (mtime_ns, size, names.clone(), Instant::now()));
    names
}

fn read_session_index(path: &Path) -> HashMap<String, String> {
    let Ok(f) = std::fs::File::open(path) else {
        return HashMap::new();
    };
    let mut reader = BufReader::new(f);
    let mut line = String::new();
    let mut out = HashMap::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(id) = v["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some(name) = v["thread_name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(id.to_string(), name.to_string());
        }
    }
    out
}

pub(crate) fn list_sessions(profile: &Profile, workdir: &str) -> Vec<AgentSession> {
    let now = crate::time::unix_now() as i64;
    let dir = dir_for(profile);
    let norm = workdir.trim_end_matches('/');
    let canon = std::fs::canonicalize(workdir).ok();
    let index_names = session_index_names(&dir);
    rollout_files(&dir)
        .into_iter()
        .filter_map(|(path, mtime_ns, size)| {
            let meta = rollout_meta(&path, mtime_ns, size);
            if meta.is_subagent || !matches_workdir(&meta, norm, canon.as_deref()) {
                return None;
            }
            let id = meta.id?;
            let title = index_names.get(&id).cloned().or(meta.title)?;
            let updated = mtime_ns / 1_000_000_000;
            Some(AgentSession {
                id,
                title,
                updated,
                turns: meta.turns,
                busy: now - updated < 60,
                live_in: None,
            })
        })
        .collect()
}

pub(crate) fn delete_session(profile: &Profile, _workdir: &str, id: &str) -> Result<()> {
    let file = codex_transcript(profile, id)
        .with_context(|| format!("codex conversation {id:?} not found"))?;
    std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
    let root = dir_for(profile);
    if let Some(map) = id_path_cache().lock().unwrap().as_mut() {
        map.remove(&(root, id.to_string()));
    }
    Ok(())
}

fn lookup_rollouts(dir: &Path, ids: &HashSet<&str>) -> HashMap<String, RolloutMeta> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let mut found = HashMap::with_capacity(ids.len());
    let mut missing = ids.clone();
    let mut candidates = Vec::new();
    {
        let mut guard = id_path_cache().lock().unwrap();
        if let Some(map) = guard.as_mut() {
            for &id in ids {
                let key = (dir.to_path_buf(), id.to_string());
                if let Some((path, used)) = map.get_mut(&key) {
                    *used = Instant::now();
                    candidates.push((id, path.clone()));
                }
            }
        }
    }

    let mut stale = Vec::new();
    for (id, path) in candidates {
        if let Some((mtime_ns, size)) = file_stamp(&path) {
            let meta = rollout_meta(&path, mtime_ns, size);
            if meta.id.as_deref() == Some(id) {
                found.insert(id.to_string(), meta);
                missing.remove(id);
                continue;
            }
        }
        stale.push((dir.to_path_buf(), id.to_string()));
    }
    if !stale.is_empty() {
        let mut guard = id_path_cache().lock().unwrap();
        if let Some(map) = guard.as_mut() {
            for key in stale {
                map.remove(&key);
            }
        }
    }

    if !missing.is_empty() {
        for (path, mtime_ns, size) in rollout_files(dir) {
            let meta = rollout_meta(&path, mtime_ns, size);
            if let Some(id) = meta.id.as_deref() {
                if missing.remove(id) {
                    cache_id_path(dir, id, &path);
                    found.insert(id.to_string(), meta);
                    if missing.is_empty() {
                        break;
                    }
                }
            }
        }
    }

    found
}

pub(crate) fn session_titles(
    profile: &Profile,
    sessions: &[(&str, &str)],
) -> Vec<(String, String)> {
    let mut wanted: HashSet<&str> = sessions.iter().map(|&(_, id)| id).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let dir = dir_for(profile);
    let index_names = session_index_names(&dir);
    let mut out = Vec::with_capacity(wanted.len());
    // Fast path: resolve any explicitly renamed sessions straight from session_index.jsonl.
    wanted.retain(|id| {
        if let Some(name) = index_names.get(*id) {
            out.push(((*id).to_string(), name.clone()));
            false
        } else {
            true
        }
    });
    if wanted.is_empty() {
        return out;
    }
    for (id, meta) in lookup_rollouts(&dir, &wanted) {
        if let Some(title) = meta.title {
            out.push((id, title));
        }
    }
    out
}

pub(crate) fn session_turns(profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
    let wanted: HashSet<&str> = sessions.iter().map(|&(_, id)| id).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let dir = dir_for(profile);
    lookup_rollouts(&dir, &wanted)
        .into_iter()
        .filter_map(|(id, meta)| (meta.turns > 0).then_some((id, meta.turns)))
        .collect()
}

pub(crate) fn session_titles_and_turns(
    profile: &Profile,
    sessions: &[(&str, &str)],
) -> super::TitlesAndTurns {
    let wanted: HashSet<&str> = sessions.iter().map(|&(_, id)| id).collect();
    if wanted.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let dir = dir_for(profile);
    let index_names = session_index_names(&dir);
    let metas = lookup_rollouts(&dir, &wanted);
    let mut titles = Vec::with_capacity(wanted.len());
    let mut turns = Vec::with_capacity(wanted.len());
    for id in wanted {
        let meta = metas.get(id);
        if let Some(title) = index_names
            .get(id)
            .cloned()
            .or_else(|| meta.and_then(|m| m.title.clone()))
        {
            titles.push((id.to_string(), title));
        }
        if let Some(t) = meta.map(|m| m.turns).filter(|&t| t > 0) {
            turns.push((id.to_string(), t));
        }
    }
    (titles, turns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::DetectKind;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pa-codex-detect-{tag}-{}-{}",
            std::process::id(),
            crate::store::new_uuid()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn codex_profile(dir: &Path) -> Profile {
        let mut p = Profile::builtin("codex").expect("builtin codex profile");
        assert_eq!(p.detect.kind, DetectKind::Codex);
        p.detect.dir = dir.to_string_lossy().into_owned();
        p
    }

    fn write_rollout(root: &Path, rel: &str, lines: &[serde_json::Value]) -> PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body: String = lines.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn discovers_lists_titles_turns_and_deletes_codex_sessions() {
        let root = temp_dir("flow");
        let profile = codex_profile(&root);

        // Pre-existing session in the target workdir
        write_rollout(
            &root,
            "2026/12/17/rollout-2026-12-17T10-00-00-old-id.jsonl",
            &[
                json!({"type": "session_meta", "payload": {"id": "old-id", "cwd": "/proj/a"}}),
                json!({"type": "event_msg", "payload": {"type": "user_message", "message": "fix build\ndetails"}}),
                json!({"type": "event_msg", "payload": {"type": "user_message", "message": "also add tests"}}),
            ],
        );

        let before = snapshot(&profile, "/proj/a");
        assert!(probe(&profile, "/proj/a", &before).unwrap().is_none());

        // New session in another workdir must be ignored
        write_rollout(
            &root,
            "2026/12/18/rollout-2026-12-18T11-00-00-other-id.jsonl",
            &[
                json!({"type": "session_meta", "payload": {"id": "other-id", "cwd": "/proj/b"}}),
                json!({"type": "event_msg", "payload": {"type": "user_message", "message": "unrelated"}}),
            ],
        );
        assert!(probe(&profile, "/proj/a", &before).unwrap().is_none());

        // New session in the target workdir using response_item format + context block
        write_rollout(
            &root,
            "2026/12/18/rollout-2026-12-18T12-00-00-new-id.jsonl",
            &[
                json!({"type": "session_meta", "payload": {"id": "new-id", "cwd": "/proj/a"}}),
                json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>ignored</environment_context>"}]}}),
                json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "implement codex history"}]}}),
            ],
        );

        assert_eq!(
            probe(&profile, "/proj/a", &before).unwrap().as_deref(),
            Some("new-id")
        );
        assert!(session_exists(&profile, "/proj/a", "new-id"));
        assert!(!session_exists(&profile, "/proj/a", "missing-id"));

        let listed = list_sessions(&profile, "/proj/a");
        assert_eq!(listed.len(), 2);
        let by_id: HashMap<&str, &AgentSession> =
            listed.iter().map(|s| (s.id.as_str(), s)).collect();
        assert_eq!(by_id["old-id"].title, "fix build");
        assert_eq!(by_id["old-id"].turns, 2);
        assert_eq!(by_id["new-id"].title, "implement codex history");
        assert_eq!(by_id["new-id"].turns, 1);

        let titles = session_titles(&profile, &[("/proj/a", "old-id"), ("/proj/a", "new-id")]);
        assert_eq!(titles.len(), 2);

        let turns = session_turns(&profile, &[("/proj/a", "old-id"), ("/proj/a", "new-id")]);
        assert_eq!(turns.len(), 2);

        delete_session(&profile, "/proj/a", "old-id").unwrap();
        assert!(!session_exists(&profile, "/proj/a", "old-id"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn excludes_subagent_threads_from_history_and_discovery() {
        let root = temp_dir("subagent");
        let profile = codex_profile(&root);

        let before = snapshot(&profile, "/proj/a");

        // Subagent worker thread sharing the project workdir must be ignored by probe and history.
        write_rollout(
            &root,
            "2026/12/18/rollout-2026-12-18T10-00-01-worker-id.jsonl",
            &[
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "worker-id",
                        "cwd": "/proj/a",
                        "source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent-id", "depth": 1}}}
                    }
                }),
                json!({"type": "event_msg", "payload": {"type": "user_message", "message": "Worker fixture 01"}}),
            ],
        );
        assert!(probe(&profile, "/proj/a", &before).unwrap().is_none());
        assert!(list_sessions(&profile, "/proj/a").is_empty());

        // Top-level CLI thread is discovered and listed.
        write_rollout(
            &root,
            "2026/12/18/rollout-2026-12-18T10-00-00-parent-id.jsonl",
            &[
                json!({"type": "session_meta", "payload": {"id": "parent-id", "cwd": "/proj/a", "source": "cli"}}),
                json!({"type": "event_msg", "payload": {"type": "user_message", "message": "Top-level fixture chat"}}),
            ],
        );
        assert_eq!(
            probe(&profile, "/proj/a", &before).unwrap().as_deref(),
            Some("parent-id")
        );
        let listed = list_sessions(&profile, "/proj/a");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "parent-id");
        assert_eq!(listed[0].title, "Top-level fixture chat");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_injected_agents_md_context_in_response_item_fallback() {
        let root = temp_dir("agents-md");
        let profile = codex_profile(&root);

        write_rollout(
            &root,
            "2026/12/18/rollout-2026-12-18T10-00-00-thread-1.jsonl",
            &[
                json!({"type": "session_meta", "payload": {"id": "thread-1", "cwd": "/proj/a", "source": "cli"}}),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "# AGENTS.md instructions for /proj/a\n\n<INSTRUCTIONS>\nUse the test conventions.\n</INSTRUCTIONS>"}]
                    }
                }),
                json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "Summarize the test fixture"}]
                    }
                }),
            ],
        );

        let listed = list_sessions(&profile, "/proj/a");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "thread-1");
        assert_eq!(listed[0].title, "Summarize the test fixture");
        assert_eq!(listed[0].turns, 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prefers_explicit_rename_from_session_index() {
        let codex_home = temp_dir("rename");
        let sessions_dir = codex_home.join("sessions");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let profile = codex_profile(&sessions_dir);

        write_rollout(
            &sessions_dir,
            "2026/12/18/rollout-2026-12-18T10-00-00-renamed-1.jsonl",
            &[
                json!({"type": "session_meta", "payload": {"id": "renamed-1", "cwd": "/proj/a", "source": "cli"}}),
                json!({"type": "event_msg", "payload": {"type": "user_message", "message": "Original opening prompt"}}),
            ],
        );
        let index = codex_home.join("session_index.jsonl");
        let index_lines = [
            json!({"id": "renamed-1", "thread_name": "First name"}),
            json!({"id": "renamed-1", "thread_name": "Explicitly renamed fixture"}),
        ];
        std::fs::write(
            &index,
            index_lines
                .iter()
                .map(|v| format!("{v}\n"))
                .collect::<String>(),
        )
        .unwrap();

        let listed = list_sessions(&profile, "/proj/a");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "Explicitly renamed fixture");

        let titles = session_titles(&profile, &[("/proj/a", "renamed-1")]);
        assert_eq!(
            titles,
            vec![(
                "renamed-1".to_string(),
                "Explicitly renamed fixture".to_string()
            )]
        );

        let _ = std::fs::remove_dir_all(&codex_home);
    }
}
