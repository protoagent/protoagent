use anyhow::{Context, Result};
use std::path::PathBuf;

use crate::paths;
use crate::profiles::{DetectKind, Profile};

/// Снимок состояния хранилища агента до запуска — чтобы найти НОВЫЙ session id.
#[derive(Debug, Clone, Default)]
pub struct Marker {
    pub kind: String,
    pub path: String,
    pub time: i64,
    /// file-glob: файлы, существовавшие до запуска (чужие живые сессии
    /// тоже меняют mtime — новым считается только новый файл).
    pub known: Vec<String>,
}

/// (*.jsonl путь, mtime нс) в каталоге.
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

/// Есть ли у агента сохранённая сессия с этим id (можно ли resume).
/// Для назначенного заранее id (claude --session-id) файла нет, пока
/// пользователь ничего не написал — тогда запускать launch, а не resume.
pub fn session_exists(profile: &Profile, workdir: &str, session_id: &str) -> bool {
    match profile.detect.kind {
        DetectKind::FileGlob => claude_dir_for(profile, workdir)
            .join(format!("{session_id}.jsonl"))
            .is_file(),
        DetectKind::Sqlite => rusqlite::Connection::open_with_flags(
            &profile.detect.db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|c| {
            c.query_row("SELECT 1 FROM session WHERE id = ?1", [session_id], |_| {
                Ok(())
            })
        })
        .is_ok(),
        _ => true,
    }
}

pub fn snapshot(profile: &Profile, workdir: &str) -> Marker {
    match profile.detect.kind {
        DetectKind::FileGlob => {
            let dir = claude_dir_for(profile, workdir);
            let files = jsonl_files(&dir);
            let (path, time) = files
                .iter()
                .max_by_key(|(_, t)| *t)
                .cloned()
                .unwrap_or_default();
            let known = files.into_iter().map(|(p, _)| p).collect();
            Marker {
                kind: "file".into(),
                path,
                time,
                known,
            }
        }
        DetectKind::Sqlite => {
            let db = PathBuf::from(&profile.detect.db);
            let mut m = Marker {
                kind: "sqlite".into(),
                path: db.to_string_lossy().to_string(),
                time: 0,
                known: Vec::new(),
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

/// Поиск нового session id после запуска.Poll с таймаутом.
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

fn probe(profile: &Profile, workdir: &str, before: &Marker) -> Result<Option<String>> {
    match profile.detect.kind {
        DetectKind::FileGlob => {
            let dir = claude_dir_for(profile, workdir);
            let live = live_sessions();
            let newest = jsonl_files(&dir)
                .into_iter()
                // known: пути до запуска и id, уже занятые другими сессиями
                .filter(|(p, _)| {
                    let id = std::path::Path::new(p).file_stem().unwrap_or_default();
                    !before.known.iter().any(|k| k == p || **k == *id)
                })
                // новый разговор, открытый в другом приложении той же папки, — не наш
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
        DetectKind::Sqlite => {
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

// ——— история агента: разговоры, уже лежащие в его хранилище для этой папки ———

/// Разговор агента, найденный в его хранилище (не обязательно наш).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentSession {
    pub id: String,
    pub title: String,
    /// unix-секунды последней активности
    pub updated: i64,
    /// разговор открыт в живом процессе — вторую копию открывать нельзя (только Fork)
    pub busy: bool,
    /// где он открыт: «Warp», «VS Code», …
    pub live_in: Option<String>,
}

/// Разговоры агента для `workdir`, свежие первыми. Ошибки/дрейф схемы — пустой список.
pub fn list_sessions(profile: &Profile, workdir: &str) -> Vec<AgentSession> {
    let mut out = match profile.detect.kind {
        DetectKind::FileGlob => {
            let now = crate::time::unix_now() as i64;
            jsonl_files(&claude_dir_for(profile, workdir))
                .into_iter()
                .filter_map(|(path, mtime_ns)| {
                    let updated = mtime_ns / 1_000_000_000;
                    let title = jsonl_title(std::path::Path::new(&path), mtime_ns)?;
                    Some(AgentSession {
                        id: std::path::Path::new(&path)
                            .file_stem()?
                            .to_string_lossy()
                            .into(),
                        title,
                        updated,
                        // процесс не найден, но файл только что писали — тоже занят
                        busy: now - updated < 60,
                        live_in: None,
                    })
                })
                .collect()
        }
        DetectKind::Sqlite => opencode_sessions(&profile.detect.db, workdir),
        _ => Vec::new(),
    };
    let live = live_sessions();
    for s in &mut out {
        if let Some(host) = live.get(&s.id) {
            s.busy = true;
            s.live_in = Some(host.clone());
        }
    }
    // живые — первыми, затем свежие
    out.sort_by_key(|a| std::cmp::Reverse((a.live_in.is_some(), a.updated)));
    out
}

/// Removes conversation `id` of `workdir` from the agent's store: Claude's transcript and its
/// sidecar folder (subagents, tool results); an opencode session is archived, which hides it
/// from opencode and from `list_sessions`.
pub fn delete_session(profile: &Profile, workdir: &str, id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty() && !id.contains(['/', '\\']) && id != "." && id != "..",
        "bad conversation id {id:?}"
    );
    match profile.detect.kind {
        DetectKind::FileGlob => {
            let file = claude_transcript(&profile.detect.dir, workdir, id);
            std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
            let side = file.with_extension("");
            if side.is_dir() {
                std::fs::remove_dir_all(&side)
                    .with_context(|| format!("removing {}", side.display()))?;
            }
            Ok(())
        }
        DetectKind::Sqlite => {
            let conn = rusqlite::Connection::open(&profile.detect.db)?;
            conn.execute_batch("PRAGMA busy_timeout=2000")?;
            let n = conn.execute(
                "UPDATE session SET time_archived = ?1 WHERE id = ?2 AND directory = ?3",
                rusqlite::params![crate::time::unix_now() as i64 * 1000, id, workdir],
            )?;
            anyhow::ensure!(n == 1, "no opencode session {id} in {workdir}");
            Ok(())
        }
        _ => anyhow::bail!("{} keeps no conversation store", profile.name),
    }
}

/// Titles of the given conversations, each `(cwd, session id)`, as `(session id, title)`:
/// one stat per Claude transcript, one query for opencode. Unknown or untitled ones are left out.
pub fn session_titles(profile: &Profile, sessions: &[(&str, &str)]) -> Vec<(String, String)> {
    match profile.detect.kind {
        DetectKind::FileGlob => sessions
            .iter()
            .filter_map(|&(cwd, id)| {
                let path = claude_transcript(&profile.detect.dir, cwd, id);
                let mt = std::fs::metadata(&path).ok()?.modified().ok()?;
                let mtime_ns = mt.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i64;
                Some((id.to_string(), jsonl_title(&path, mtime_ns)?))
            })
            .collect(),
        DetectKind::Sqlite => opencode_titles(&profile.detect.db, sessions),
        _ => Vec::new(),
    }
}

fn opencode_titles(db: &str, sessions: &[(&str, &str)]) -> Vec<(String, String)> {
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

fn opencode_sessions(db: &str, workdir: &str) -> Vec<AgentSession> {
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Vec::new();
    };
    let _ = conn.execute_batch("PRAGMA busy_timeout=2000");
    // дочерние (subagent) и архивные — не разговоры пользователя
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
            busy: false,
            live_in: None,
        })
    });
    rows.map(|it| it.flatten().collect()).unwrap_or_default()
}

/// A title `jsonl_title` has not been asked for in this long is dropped when another one is
/// added: a long-lived daemon otherwise holds every transcript it ever saw. By idle time, not by
/// count: the history list asks for every conversation of a folder at once.
const TITLE_IDLE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Заголовок разговора Claude: customTitle › aiTitle › первый настоящий запрос.
/// None: no title and no request in the conversation. Cached by mtime:
/// файлы бывают по десяткам МБ, а UI спрашивает каждые 2 с.
fn jsonl_title(path: &std::path::Path, mtime_ns: i64) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;
    /// путь → (mtime, заголовок, last asked)
    type TitleCache = HashMap<std::path::PathBuf, (i64, Option<String>, Instant)>;
    static CACHE: Mutex<Option<TitleCache>> = Mutex::new(None);
    if let Some((m, t, used)) = CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .get_mut(path)
    {
        if *m == mtime_ns {
            *used = Instant::now();
            return t.clone();
        }
    }
    let t = read_jsonl_title(path);
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if !cache.contains_key(path) {
        cache.retain(|_, e| e.2.elapsed() < TITLE_IDLE);
    }
    cache.insert(path.to_path_buf(), (mtime_ns, t.clone(), Instant::now()));
    t
}

fn read_jsonl_title(path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const WINDOW: u64 = 256 * 1024;
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    // начало — первый запрос; хвост — последний aiTitle/customTitle (переписываются)
    let mut head = Vec::new();
    (&mut f).take(WINDOW).read_to_end(&mut head).ok()?;
    let mut tail = Vec::new();
    if len > WINDOW {
        f.seek(SeekFrom::Start(len - WINDOW)).ok()?;
        f.read_to_end(&mut tail).ok()?;
    }
    let mut first_prompt = None;
    let (mut ai, mut custom) = (None, None);
    for chunk in [&head, &tail] {
        for line in String::from_utf8_lossy(chunk).lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue; // обрезанная строка на краю окна
            };
            match v["type"].as_str() {
                Some("custom-title") => custom = v["customTitle"].as_str().map(String::from),
                Some("ai-title") => ai = v["aiTitle"].as_str().map(String::from),
                Some("summary") if ai.is_none() => ai = v["summary"].as_str().map(String::from),
                Some("user") if first_prompt.is_none() && v["isMeta"] != true => {
                    // a string, or parts when an image is attached: the first text part
                    let c = &v["message"]["content"];
                    let text = c.as_str().or_else(|| {
                        c.as_array()?.iter().find(|p| p["type"] == "text")?["text"].as_str()
                    });
                    if let Some(s) = text {
                        let s = s.trim();
                        // служебное: <command-name>, <local-command-stdout>…
                        if !s.is_empty() && !s.starts_with('<') {
                            first_prompt = Some(s.lines().next().unwrap_or(s).to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Claude titles a conversation only once it has a request (one started by a /command too)
    custom.or(ai).or(first_prompt)
}

// ——— живые разговоры: открыты сейчас в каком-то процессе ———

/// id разговора → где он открыт («Warp», «VS Code», «protoagent», …).
/// Claude передаёт `CLAUDE_CODE_SESSION_ID` своим дочерним процессам (хуки,
/// MCP-серверы живут всю сессию); продолженные разговоры видны и в аргументах
/// (`--resume <id>`, `--session-id <id>`, opencode `-s/--session <id>`).
/// Кэш на 2 с: UI спрашивает при каждом обновлении.
pub fn live_sessions() -> std::collections::HashMap<String, String> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    type Live = std::collections::HashMap<String, String>;
    static CACHE: Mutex<Option<(Instant, Live)>> = Mutex::new(None);
    if let Some((t, m)) = CACHE.lock().unwrap().as_ref() {
        if t.elapsed() < Duration::from_secs(2) {
            return m.clone();
        }
    }
    let m = scan_live();
    *CACHE.lock().unwrap() = Some((Instant::now(), m.clone()));
    m
}

fn scan_live() -> std::collections::HashMap<String, String> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<IdCache>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(IdCache::default);
    let pids = protoagent_sys::pids();
    let alive: std::collections::HashSet<i32> = pids.iter().copied().collect();
    cache.retain(|pid, _| alive.contains(pid)); // a reused pid has another start time anyway
    scan_live_with(pids, |pid| match protoagent_sys::started(pid) {
        Some(key) => cached_ids(cache, pid, key, session_ids),
        None => Vec::new(), // gone
    })
}

/// pid -> ((start time, comm), session ids it carries). argv and env of a process are fixed until
/// exec, which keeps pid and start time but changes comm; so a known key skips re-reading them
/// (two reads per process on Linux, two KERN_PROCARGS2 sysctls on macOS).
type IdCache = std::collections::HashMap<i32, ((u64, String), Vec<String>)>;

fn cached_ids(
    cache: &mut IdCache,
    pid: i32,
    key: (u64, String),
    read: impl FnOnce(i32) -> Vec<String>,
) -> Vec<String> {
    match cache.get(&pid) {
        Some((k, ids)) if *k == key => ids.clone(),
        _ => {
            let ids = read(pid);
            cache.insert(pid, (key, ids.clone()));
            ids
        }
    }
}

/// Session ids a process holds: from an agent's argv, then from `CLAUDE_CODE_SESSION_ID`.
fn session_ids(pid: i32) -> Vec<String> {
    let mut ids = Vec::new();
    // аргументы агента
    if let Some(args) = protoagent_sys::args(pid) {
        let prog = args
            .first()
            .and_then(|a| a.rsplit('/').next())
            .unwrap_or("")
            .to_string();
        if prog == "claude" || prog == "opencode" || prog.ends_with("/claude") {
            for w in args.windows(2) {
                if matches!(
                    w[0].as_str(),
                    "--resume" | "-r" | "--session-id" | "--session" | "-s"
                ) && !w[1].starts_with('-')
                    && !w[1].is_empty()
                {
                    ids.push(w[1].clone());
                }
            }
        }
    }
    // дочерние процессы claude: id сессии в окружении
    let env = protoagent_sys::env(pid).unwrap_or_default();
    if let Some(id) = env
        .iter()
        .find_map(|kv| kv.strip_prefix("CLAUDE_CODE_SESSION_ID="))
    {
        if !id.is_empty() {
            ids.push(id.to_string());
        }
    }
    ids
}

fn scan_live_with(
    pids: Vec<i32>,
    mut ids_of: impl FnMut(i32) -> Vec<String>,
) -> std::collections::HashMap<String, String> {
    let mut out: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let me = std::process::id() as i32;
    for pid in pids {
        if pid == me {
            continue; // сам читатель (UI/CLI) мог унаследовать id — он не владелец
        }
        for id in ids_of(pid) {
            // узнаваемое приложение важнее «another terminal» (процесс мог унаследовать
            // id и отвязаться от дерева — например, окно, запущенное из сессии claude)
            if out.get(&id).is_none_or(|h| h == "another terminal") {
                // host is not cached: an ancestor can exit and the process gets re-parented
                out.insert(id, host_of(pid));
            }
        }
    }
    out
}

/// The Mac app a binary belongs to: the outermost `X.app` in its path (VS Code's terminal
/// runs under `Visual Studio Code.app/…/Code Helper.app/…`), with the names users know.
fn mac_app(exe: &std::path::Path) -> Option<String> {
    let app = exe
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .find_map(|c| c.strip_suffix(".app"))?;
    Some(
        match app {
            "Visual Studio Code" => "VS Code",
            "iTerm" => "iTerm2",
            a => a,
        }
        .to_string(),
    )
}

/// Приложение, в котором работает процесс: первый узнаваемый предок.
fn host_of(pid: i32) -> String {
    let mut p = pid;
    for _ in 0..24 {
        let Some(info) = protoagent_sys::proc_info(p) else {
            break;
        };
        let comm = info.comm.as_str();
        let name = match comm {
            c if c.starts_with("warp") => Some("Warp"),
            "protoagentd" => Some("protoagent"),
            "code" | "code-insiders" | "cursor" => Some("VS Code"),
            c if c.starts_with("gnome-terminal") => Some("GNOME Terminal"),
            "konsole" => Some("Konsole"),
            "kitty" => Some("kitty"),
            "alacritty" => Some("Alacritty"),
            c if c.starts_with("wezterm") => Some("WezTerm"),
            c if c.starts_with("tmux") => Some("tmux"),
            "sshd" => Some("ssh"),
            _ => None,
        };
        if let Some(n) = name {
            return n.into();
        }
        if let Some(app) = protoagent_sys::exe_path(p).and_then(|e| mac_app(&e)) {
            return app;
        }
        let ppid = info.ppid;
        if ppid <= 1 {
            break;
        }
        p = ppid;
    }
    "another terminal".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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
        assert!(!m.path.is_empty(), "{m:?}");
        assert!(m.known.contains(&a.to_string_lossy().into_owned()), "{m:?}");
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
    fn mac_app_names_the_outer_bundle() {
        let app = |p: &str| mac_app(Path::new(p));
        assert_eq!(
            app("/Applications/Warp.app/Contents/MacOS/stable").as_deref(),
            Some("Warp")
        );
        assert_eq!(
            app("/Applications/iTerm.app/Contents/MacOS/iTermServer-3.6.10").as_deref(),
            Some("iTerm2")
        );
        assert_eq!(
            app("/Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper").as_deref(),
            Some("VS Code")
        );
        assert_eq!(
            app("/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal").as_deref(),
            Some("Terminal")
        );
        assert_eq!(app("/usr/bin/tmux"), None);
    }

    #[test]
    fn cached_ids_reread_only_a_new_process() {
        let mut cache = IdCache::default();
        let mut reads = 0;
        let mut get = |cache: &mut IdCache, pid, start, comm: &str| {
            cached_ids(cache, pid, (start, comm.into()), |p| {
                reads += 1;
                vec![format!("s{p}-{start}-{comm}")]
            })
        };
        assert_eq!(get(&mut cache, 7, 100, "claude"), ["s7-100-claude"]);
        assert_eq!(get(&mut cache, 7, 100, "claude"), ["s7-100-claude"]);
        // exec in place: same pid and start time, new comm
        assert_eq!(get(&mut cache, 7, 100, "node"), ["s7-100-node"]);
        // pid reused by a new process
        assert_eq!(get(&mut cache, 7, 200, "node"), ["s7-200-node"]);
        assert_eq!(get(&mut cache, 8, 100, "node"), ["s8-100-node"]);
        assert_eq!(reads, 4);
    }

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

    /// Cached scan vs the uncached one (argv + env of every process, the previous code) on the
    /// live process table, with timings.
    /// `cargo test --release -p protoagent-core --lib scan_matches -- --ignored --nocapture`
    #[test]
    #[ignore = "timing on the live process table"]
    fn scan_matches_uncached_scan() {
        type Live = std::collections::HashMap<String, String>;
        let time = |f: &dyn Fn() -> Live| {
            let t = std::time::Instant::now();
            let m = f();
            (t.elapsed(), m)
        };
        let full = || scan_live_with(protoagent_sys::pids(), session_ids);
        let (cold, _) = time(&scan_live);
        for _ in 0..5 {
            let (tf, a) = time(&full);
            let (tc, b) = time(&scan_live);
            let (_, c) = time(&full);
            eprintln!(
                "pids {} uncached {tf:?} cached {tc:?} (first cached {cold:?}) sessions {}",
                protoagent_sys::pids().len(),
                b.len()
            );
            // the table may change between scans; the cached result must equal a neighbour
            assert!(
                a == b || b == c,
                "uncached {a:?}\ncached {b:?}\nuncached {c:?}"
            );
        }
    }
}
