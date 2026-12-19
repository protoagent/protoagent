//! Claude Code conversation store: `<dir>/<session_id>.jsonl` files, titles and cleanup.

use anyhow::{Context, Result};
use std::path::PathBuf;

use super::{live_sessions, AgentSession, Marker};
use crate::paths;
use crate::profiles::Profile;

/// (*.jsonl path, mtime ns) in directory.
fn jsonl_files(dir: &PathBuf) -> Vec<(String, i64)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("jsonl"))
        .filter_map(|e| {
            let mt = e.metadata().ok()?.modified().ok()?;
            let t = mt.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i64;
            Some((e.path().to_string_lossy().to_string(), t))
        })
        .collect()
}

pub(super) fn dir_for(profile: &Profile, workdir: &str) -> PathBuf {
    claude_dir(&profile.detect.dir, workdir)
}

/// Claude's conversation folder for `cwd` under a profile's `detect.dir` template
/// (`{dir_dash}` = the encoded cwd); an empty template is Claude's default folder.
pub fn claude_dir(template: &str, cwd: &str) -> PathBuf {
    if template.is_empty() {
        return paths::claude_project_dir(cwd);
    }
    PathBuf::from(template.replace("{dir_dash}", &paths::claude_encode_path(cwd)))
}

/// The transcript of conversation `session_id` in `cwd` under a `detect.dir` template.
pub fn claude_transcript(template: &str, cwd: &str, session_id: &str) -> PathBuf {
    claude_dir(template, cwd).join(format!("{session_id}.jsonl"))
}

pub(crate) fn session_exists(profile: &Profile, workdir: &str, session_id: &str) -> bool {
    dir_for(profile, workdir)
        .join(format!("{session_id}.jsonl"))
        .is_file()
}

pub(crate) fn snapshot(profile: &Profile, workdir: &str) -> Marker {
    let dir = dir_for(profile, workdir);
    let files = jsonl_files(&dir);
    let (path, time) = files
        .iter()
        .max_by_key(|(_, t)| *t)
        .cloned()
        .unwrap_or_default();
    let known = files.into_iter().map(|(p, _)| p).collect();
    Marker::Claude { path, time, known }
}

pub(crate) fn probe(profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
    let Marker::Claude { known, .. } = before else {
        return Ok(None);
    };
    let dir = dir_for(profile, workdir);
    let live = live_sessions();
    let newest = jsonl_files(&dir)
        .into_iter()
        // known: paths before launch and ids already claimed by other sessions
        .filter(|(p, _)| {
            let id = std::path::Path::new(p).file_stem().unwrap_or_default();
            !known.iter().any(|k| k == p || **k == *id)
        })
        // a new conversation opened in another app for the same folder is not ours
        .filter(|(p, _)| {
            let id = std::path::Path::new(p).file_stem().unwrap_or_default();
            live.get(&*id.to_string_lossy())
                .is_none_or(|h| h == "protoagent")
        })
        .max_by_key(|(_, t)| *t);
    Ok(newest.map(|(p, _)| {
        std::path::Path::new(&p)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    }))
}

pub(crate) fn list_sessions(profile: &Profile, workdir: &str) -> Vec<AgentSession> {
    let now = crate::time::unix_now() as i64;
    jsonl_files(&dir_for(profile, workdir))
        .into_iter()
        .filter_map(|(path, mtime_ns)| {
            let updated = mtime_ns / 1_000_000_000;
            let (title, turns) = jsonl_meta(std::path::Path::new(&path), mtime_ns);
            let title = title?;
            Some(AgentSession {
                id: std::path::Path::new(&path)
                    .file_stem()?
                    .to_string_lossy()
                    .into(),
                title,
                updated,
                turns,
                // process not found, but file was just written — also busy
                busy: now - updated < 60,
                live_in: None,
            })
        })
        .collect()
}

pub(crate) fn delete_session(profile: &Profile, workdir: &str, id: &str) -> Result<()> {
    let file = claude_transcript(&profile.detect.dir, workdir, id);
    std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
    let side = file.with_extension("");
    if side.is_dir() {
        std::fs::remove_dir_all(&side).with_context(|| format!("removing {}", side.display()))?;
    }
    Ok(())
}

pub(crate) fn session_titles(
    profile: &Profile,
    sessions: &[(&str, &str)],
) -> Vec<(String, String)> {
    sessions
        .iter()
        .filter_map(|&(cwd, id)| {
            let path = claude_transcript(&profile.detect.dir, cwd, id);
            let mt = std::fs::metadata(&path).ok()?.modified().ok()?;
            let mtime_ns = mt.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i64;
            Some((id.to_string(), jsonl_meta(&path, mtime_ns).0?))
        })
        .collect()
}

pub(crate) fn session_turns(profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, u32)> {
    sessions
        .iter()
        .filter_map(|&(cwd, id)| {
            let path = claude_transcript(&profile.detect.dir, cwd, id);
            let mt = std::fs::metadata(&path).ok()?.modified().ok()?;
            let mtime_ns = mt.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i64;
            let turns = jsonl_meta(&path, mtime_ns).1;
            (turns > 0).then(|| (id.to_string(), turns))
        })
        .collect()
}

/// An entry `jsonl_meta` has not been asked for in this long is dropped when another one is
/// added: a long-lived daemon otherwise holds every transcript it ever saw. By idle time, not by
/// count: the history list asks for every conversation of a folder at once.
const TITLE_IDLE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Claude conversation title (customTitle › aiTitle › first real prompt) and user request
/// count. Cached by mtime: files can be tens of MB, and UI polls every 2 s.
fn jsonl_meta(path: &std::path::Path, mtime_ns: i64) -> (Option<String>, u32) {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;
    /// path → (mtime, title, turn count, last asked)
    type MetaCache = HashMap<std::path::PathBuf, (i64, Option<String>, u32, Instant)>;
    static CACHE: Mutex<Option<MetaCache>> = Mutex::new(None);
    if let Some((m, t, turns, used)) = CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .get_mut(path)
    {
        if *m == mtime_ns {
            *used = Instant::now();
            return (t.clone(), *turns);
        }
    }
    let (t, turns) = read_jsonl_meta(path);
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if !cache.contains_key(path) {
        cache.retain(|_, e| e.3.elapsed() < TITLE_IDLE);
    }
    cache.insert(
        path.to_path_buf(),
        (mtime_ns, t.clone(), turns, Instant::now()),
    );
    (t, turns)
}

fn read_jsonl_meta(path: &std::path::Path) -> (Option<String>, u32) {
    use std::io::{BufRead, BufReader};
    let Ok(f) = std::fs::File::open(path) else {
        return (None, 0);
    };
    let mut reader = BufReader::new(f);
    let mut line = String::new();
    let mut first_prompt = None;
    let (mut ai, mut custom) = (None, None);
    let mut turns: u32 = 0;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Fast pre-filter: skip assistant/progress/etc. lines without JSON parsing.
        if !line.contains("\"user\"") && !line.contains("-title\"") && !line.contains("\"summary\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("custom-title") => custom = v["customTitle"].as_str().map(String::from),
            Some("ai-title") => ai = v["aiTitle"].as_str().map(String::from),
            Some("summary") if ai.is_none() => ai = v["summary"].as_str().map(String::from),
            Some("user") if v["isSidechain"] != true && v["isMeta"] != true => {
                if matches!(
                    crate::activity::prompt(&v),
                    Some((
                        crate::activity::Origin::Person | crate::activity::Origin::Command,
                        _
                    ))
                ) {
                    turns = turns.saturating_add(1);
                }
                if first_prompt.is_none() {
                    // a string, or parts when an image is attached: the first text part
                    let c = &v["message"]["content"];
                    let text = c.as_str().or_else(|| {
                        c.as_array()?.iter().find(|p| p["type"] == "text")?["text"].as_str()
                    });
                    if let Some(s) = text {
                        let s = s.trim();
                        // internal/meta: <command-name>, <local-command-stdout>…
                        if !s.is_empty() && !s.starts_with('<') {
                            first_prompt = Some(s.lines().next().unwrap_or(s).to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    // Claude titles a conversation only once it has a request (one started by a /command too)
    (custom.or(ai).or(first_prompt), turns)
}

#[cfg(test)]
mod tests {
    use crate::detect::{delete_session, snapshot};
    use crate::profiles::{DetectKind, Profile};

    /// A transcript that vanishes during the scan (here a dangling link: listed, but gone
    /// when followed) does not abort it into an empty marker (#218).
    #[test]
    fn snapshot_survives_a_vanished_jsonl() {
        let dir = std::env::temp_dir().join(format!("pa-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let a = dir.join("a.jsonl");
        std::fs::write(&a, "{}\n").expect("write");
        std::os::unix::fs::symlink(dir.join("missing"), dir.join("gone.jsonl")).expect("link");
        let mut profile = Profile::default();
        profile.detect.kind = DetectKind::FileGlob;
        profile.detect.dir = dir.to_string_lossy().into_owned();
        let m = snapshot(&profile, "/w");
        let super::Marker::Claude { path, known, .. } = &m else {
            panic!("expected Marker::Claude, got {m:?}");
        };
        assert!(!path.is_empty(), "{m:?}");
        assert!(known.contains(&a.to_string_lossy().into_owned()), "{m:?}");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// Deleting a Claude conversation removes the transcript and its sidecar folder, leaves
    /// the neighbours, and refuses an id that would leave the folder.
    #[test]
    fn delete_session_removes_transcript_and_sidecar() {
        let dir = std::env::temp_dir().join(format!("pa-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/subagents")).expect("mkdir");
        std::fs::write(dir.join("a.jsonl"), "{}\n").expect("write");
        std::fs::write(dir.join("b.jsonl"), "{}\n").expect("write");
        let mut profile = Profile::default();
        profile.detect.kind = DetectKind::FileGlob;
        profile.detect.dir = dir.to_string_lossy().into_owned();
        delete_session(&profile, "/w", "a").expect("delete");
        assert!(!dir.join("a.jsonl").exists() && !dir.join("a").exists());
        assert!(dir.join("b.jsonl").exists());
        assert!(delete_session(&profile, "/w", "../b").is_err());
        assert!(delete_session(&profile, "/w", "a").is_err(), "already gone");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn session_turns_counts_user_requests_and_skips_tool_results() {
        let dir = std::env::temp_dir().join(format!("pa-turns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let transcript = concat!(
            r#"{"type":"user","message":{"content":"first question"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1"}]}}"#,
            "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#,
            "\n",
            r#"{"type":"user","isSidechain":true,"message":{"content":"subagent prompt"}}"#,
            "\n",
            r#"{"type":"user","isMeta":true,"message":{"content":"meta prompt"}}"#,
            "\n",
            r#"{"type":"user","message":{"content":"second question"}}"#,
            "\n",
            r#"{"type":"ai-title","aiTitle":"My Session"}"#,
            "\n",
        );
        std::fs::write(dir.join("s1.jsonl"), transcript).expect("write");
        let mut profile = Profile::default();
        profile.detect.kind = DetectKind::FileGlob;
        profile.detect.dir = dir.to_string_lossy().into_owned();
        let listed = super::list_sessions(&profile, "/w");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "My Session");
        assert_eq!(listed[0].turns, 2);
        let turns = super::session_turns(&profile, &[("/w", "s1")]);
        assert_eq!(turns, vec![("s1".into(), 2)]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
