use crate::hub::Hub;
use crate::log::RotatingLog;
use crate::pty::PtyChild;
use protoagent_protocol::{Health, SessionInfo};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// `(mtime, len)` of a file a cached result was read from.
pub type LoopKey = (Option<std::time::SystemTime>, u64);

pub use protoagent_protocol::Status;

/// The named session is not in the registry; answered with `ERR_NOT_FOUND`.
#[derive(Debug, thiserror::Error)]
#[error("session \"{0}\" not found")]
pub struct SessionNotFound(pub String);

/// With Claude hooks (`{hooks}`) the agent reports its turns, so a fresh run starts idle:
/// nothing to do until the first prompt.
pub fn reports_turns(cmd: &str) -> bool {
    cmd.contains(" notify --kind stop")
}

/// The question a turn ended on, if any: the reply's last line, ignoring closing markup.
/// shortcut: a text heuristic, Claude's `Stop` hook has no "asked the user" field; use one if
/// it appears.
pub fn closing_question(reply: &str) -> Option<&str> {
    let line = reply.lines().rfind(|l| !l.trim().is_empty())?.trim();
    line.trim_end_matches(['*', '_', '`', '"', ')'])
        .ends_with(['?', '？'])
        .then_some(line)
}

/// Сессия демона. name = assignment id.
pub struct Session {
    pub name: String,
    pub profile_name: String,
    pub cmd: String,
    pub workdir: PathBuf,
    pub info: Mutex<SessionInfo>,
    pub hub: Hub,
    pub log: Mutex<RotatingLog>,
    /// the session's terminal as the agent drew it; fed with the log, under its lock, so a
    /// snapshot and the log offset always agree
    pub screen: Mutex<crate::screen::Screen>,
    /// a stopped session loaded at start: its screen is built from the log tail on first use
    /// (`screen_locked`), not for every session before the socket is bound
    pub screen_pending: AtomicBool,
    /// the wait came from a prompt on screen (a hook or a bell: a permission, a subagent's
    /// question), not from the question a turn ended on; only an answer closes it
    pub prompt_open: AtomicBool,
    pub child: Mutex<Option<Arc<PtyChild>>>,
    pub finalizing: AtomicBool,
    pub user_stopped: AtomicBool,
    pub out_bytes: AtomicU64,
    pub peak_mem_kb: AtomicU64,
    /// текущие RSS (КБ) и число процессов дерева сессии — пишет watchdog
    pub rss_kb: AtomicU64,
    pub pids: AtomicU64,
    pub cpu_ms: AtomicU64,
    pub cpu_pct: AtomicU64,
    pub disk_read: AtomicU64,
    pub disk_write: AtomicU64,
    /// the systemd scope found for the child with this pid (watchdog): it does not change while
    /// the process runs; a restart brings a new pid
    pub scope: Mutex<Option<(i32, PathBuf)>>,
    /// the loop scan of the transcript and the `(mtime, len)` it was read at (watchdog)
    pub loop_scan: Mutex<Option<(LoopKey, protoagent_core::stats::LoopScan)>>,
    /// a hash of the transcript's artifacts as the watchdog last saw them; 0 = not seen yet
    pub arts_sig: AtomicU64,
    pub extracted_path: PathBuf,
    pub stats_path: PathBuf,
    /// the profile's `detect.dir` template: where Claude keeps this session's transcript
    /// ("" = Claude's default folder; set by spawn, the watchdog reads it)
    pub detect_dir: String,
}

impl Session {
    /// Session of assignment `name` (its log and data files are named after it); run counters
    /// start at zero. The one place a Session is built — fields used to be filled in twice.
    pub fn new(
        name: &str,
        profile_name: &str,
        cmd: &str,
        info: SessionInfo,
        child: Option<Arc<PtyChild>>,
        logs_dir: &std::path::Path,
    ) -> Self {
        let workdir = PathBuf::from(&info.workdir);
        let data = workdir.join(protoagent_core::store::ASSIGNMENTS_DIR);
        Self {
            name: name.to_string(),
            profile_name: profile_name.to_string(),
            cmd: cmd.to_string(),
            workdir,
            info: Mutex::new(info),
            hub: Hub::new(),
            log: Mutex::new(RotatingLog::new(
                logs_dir.join(name),
                logs_dir.to_path_buf(),
            )),
            // the PTY starts at 80×24 (PtyChild::spawn); resize() keeps both in step
            screen: Mutex::new(crate::screen::Screen::new(80, 24)),
            child: Mutex::new(child),
            finalizing: AtomicBool::default(),
            user_stopped: AtomicBool::default(),
            out_bytes: AtomicU64::default(),
            peak_mem_kb: AtomicU64::default(),
            rss_kb: AtomicU64::default(),
            pids: AtomicU64::default(),
            cpu_ms: AtomicU64::default(),
            cpu_pct: AtomicU64::default(),
            disk_read: AtomicU64::default(),
            disk_write: AtomicU64::default(),
            scope: Mutex::new(None),
            loop_scan: Mutex::new(None),
            arts_sig: AtomicU64::default(),
            screen_pending: AtomicBool::new(false),
            prompt_open: AtomicBool::new(false),
            extracted_path: data.join(format!("{name}.extracted.json")),
            stats_path: data.join(format!("{name}.stats.json")),
            detect_dir: String::new(),
        }
    }

    /// The screen, built from the log tail first if it is still pending. `log` is the session's
    /// log, locked by the caller: the screen is fed under it, so the snapshot and the log
    /// offset agree (lock order: log, then screen).
    pub fn screen_locked(
        &self,
        log: &RotatingLog,
    ) -> std::sync::MutexGuard<'_, crate::screen::Screen> {
        let mut screen = self.screen.lock().unwrap();
        if self.screen_pending.swap(false, Ordering::AcqRel) {
            screen.feed(&log.tail(SCREEN_TAIL));
        }
        screen
    }

    /// Resizes the PTY and the daemon's copy of the screen together.
    pub fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.screen.lock().unwrap().resize(cols, rows);
        match self.child.lock().unwrap().clone() {
            Some(child) => child.resize(cols, rows),
            None => Ok(()),
        }
    }

    pub fn status(&self) -> Status {
        self.info.lock().unwrap().status
    }

    /// Marks the session as waiting for the user (`Some(message)`, "" keeps the last one) or
    /// not (`None`). True if that changed anything clients see.
    pub fn set_waiting(&self, message: Option<&str>) -> bool {
        let mut info = self.info.lock().unwrap();
        let Some(message) = message else {
            self.prompt_open.store(false, Ordering::Relaxed);
            let was = !info.waiting_since.is_empty();
            info.waiting_since.clear();
            info.waiting_msg.clear();
            return was;
        };
        // only a running agent can wait for anything
        if info.status != Status::Running {
            return false;
        }
        // one line, bounded: it rides in every session list
        let message: String = message
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(200)
            .collect();
        let mut changed = false;
        if info.waiting_since.is_empty() {
            info.waiting_since = protoagent_protocol::now_rfc3339();
            changed = true;
        }
        if !message.is_empty() && info.waiting_msg != message {
            info.waiting_msg = message;
            changed = true;
        }
        changed
    }

    /// A prompt on screen waits for the user: a `Notification` hook, a bell. Unlike a closing
    /// question, the end of a turn does not close it (`end_turn`).
    pub fn set_prompt(&self, message: &str) -> bool {
        let changed = self.set_waiting(Some(message));
        if !self.info.lock().unwrap().waiting_since.is_empty() {
            self.prompt_open.store(true, Ordering::Relaxed);
        }
        changed
    }

    /// The `Stop` hook: the turn ended on `reply`. Its closing question waits for the user;
    /// without one the last turn's question is over, but an open prompt stays (a subagent's
    /// permission request outlives the main agent's turn).
    pub fn end_turn(&self, reply: &str) -> bool {
        let idle = self.set_idle(true);
        match closing_question(reply) {
            Some(q) => self.set_waiting(Some(q)) | idle,
            None if self.prompt_open.load(Ordering::Relaxed) => idle,
            None => self.set_waiting(None) | idle,
        }
    }

    /// The agent finished its turn (`true`) or got a prompt (`false`). True if that changed.
    pub fn set_idle(&self, idle: bool) -> bool {
        let mut info = self.info.lock().unwrap();
        let changed = info.idle != idle || idle;
        info.idle = idle;
        if idle {
            info.idle_since = protoagent_protocol::now_rfc3339();
        }
        changed
    }

    /// Input from the user answers a waiting agent, except focus reports (`CSI I` / `CSI O`)
    /// and SGR mouse wheel/motion reports: the terminal sends those when its pane gains focus
    /// or the pointer scrolls over it, nobody answered anything. Clicks still count.
    pub fn user_input(&self, data: &[u8]) -> bool {
        let mut rest = data;
        while let Some(r) = rest
            .strip_prefix(b"\x1b[I")
            .or_else(|| rest.strip_prefix(b"\x1b[O"))
            .or_else(|| skip_passive_mouse(rest))
        {
            rest = r;
        }
        let cleared = !rest.is_empty() && self.set_waiting(None);
        if cleared {
            // which bytes count as an answer: the one thing a log can't reconstruct later
            let head = String::from_utf8_lossy(&rest[..rest.len().min(24)]);
            eprintln!("[state] {}: waiting cleared by input {head:?}", self.name);
        }
        cleared
    }

    pub fn set_status(&self, s: Status, exit_code: i32) {
        {
            let mut info = self.info.lock().unwrap();
            info.status = s;
            info.exit_code = exit_code;
            // a new run or an exit: whatever the agent waited for is gone
            self.prompt_open.store(false, Ordering::Relaxed);
            info.waiting_since.clear();
            info.waiting_msg.clear();
            info.idle_since.clear();
            if s == Status::Running {
                info.idle = reports_turns(&self.cmd);
                info.started_at = protoagent_protocol::now_rfc3339();
                info.finished_at = String::new();
                info.pid = self
                    .child
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|c| c.pid)
                    .unwrap_or(0);
            } else {
                info.finished_at = protoagent_protocol::now_rfc3339();
                info.pid = 0;
            }
        }
        let code = if s == Status::Running { 0 } else { exit_code };
        self.hub.send_status(s.as_str(), code);
    }

    /// Снимок + живые метрики (у остановленной сессии rss/pids = 0).
    pub fn snapshot(&self) -> SessionInfo {
        let mut info = self.info.lock().unwrap().clone();
        let running = info.status == Status::Running;
        info.rss_kb = if running {
            self.rss_kb.load(Ordering::Relaxed)
        } else {
            0
        };
        info.pids = if running {
            self.pids.load(Ordering::Relaxed)
        } else {
            0
        };
        if !running {
            // the watchdog stops counting once the session ends
            info.subagents_active = 0;
            info.loop_active = false;
        }
        info.peak_kb = self.peak_mem_kb.load(Ordering::Relaxed);
        info.out_bytes = self.out_bytes.load(Ordering::Relaxed);
        info.cpu_ms = self.cpu_ms.load(Ordering::Relaxed);
        info.cpu_pct = if running {
            self.cpu_pct.load(Ordering::Relaxed)
        } else {
            0
        };
        info.disk_read = self.disk_read.load(Ordering::Relaxed);
        info.disk_write = self.disk_write.load(Ordering::Relaxed);
        info
    }

    /// Финализация (идемпотентна).
    pub fn finalize(&self, exit_code: i32) {
        if self.finalizing.swap(true, Ordering::SeqCst) {
            return;
        }
        let user_stopped = self.user_stopped.load(Ordering::SeqCst);
        let status = if user_stopped || exit_code == 0 {
            Status::Stopped
        } else {
            Status::Failed
        };
        self.set_status(status, exit_code);
        if let Some(c) = self.child.lock().unwrap().take() {
            c.set_done(); // stop() waits for exactly this
        }
    }
}

/// Log bytes a stopped session's screen is rebuilt from.
pub const SCREEN_TAIL: usize = 512 * 1024;

/// Клонируемый реестр: Arc-внутри.
///
/// # Lock order
///
/// A lock on the left may be held while taking one on its right, never the reverse:
///
/// - `Manager::spawn_lock` → everything below: a spawn holds it across registry lookups,
///   `persist` and the new session's `child`. Nothing takes it while holding another lock.
/// - `persist_lock` → `sessions` → `Session::info` (`persist_now` snapshots every session).
/// - `sessions` → `Session::child` (reaper, `health`), `sessions` → `Session::info`
///   (`sid_taken`, `list`, watchdog), `sessions` → `exits` (watchdog prunes it).
/// - `Session::info` → `Session::child` (`set_status` reads the pid); the watchdog lets go
///   of `child` before taking `info` for that reason.
/// - `Session::log` → `Session::screen` and `Session::log` → `Hub` subscribers: the PTY reader
///   appends, feeds the screen and broadcasts under the log lock; attach reads the tail or
///   the screen snapshot and subscribes under it. A stopped session's screen is built from
///   the log tail on first use, under the log lock too (`Session::screen_locked`).
/// - `Manager::assign_lock` is a leaf: it guards assignment files only, and its holders
///   (`assignments.rs`, discovery) take no other lock under it and call `ensure` / `delete`
///   (`spawn_lock`) only before taking it or after letting it go. `assignment_create` checks
///   the role's live session before taking it and runs `git worktree add` between two holds.
/// - `Manager::watch_cache` → `sessions` (`watch_update` lists under it, one build per
///   generation).
/// - `Session::child` → `PtyChild::done` (`finish` sets it while taking the child).
/// - `exits`, `changes`, `PtyChild::done` and the `PtyChild` writer/master locks are leaves.
#[derive(Clone)]
pub struct Registry {
    pub sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// pid → exit code. Пишет reaper-поток, читает ридер сессии при EOF.
    /// The condvar wakes readers waiting for a code (`record_exit`, `wait_exit`).
    pub exits: Arc<(Mutex<HashMap<i32, i32>>, std::sync::Condvar)>,
    /// protoagent home this daemon serves: sessions.json, logs, the index, agents.d, projects,
    /// recents, General and the GitHub cache all derive from it
    pub home: PathBuf,
    pub logs_dir: PathBuf,
    /// Демон гасится: сессии останавливает он сам — в sessions.json они
    /// остаются running, чтобы следующий старт их поднял (resume-on-start).
    pub shutdown: Arc<AtomicBool>,
    /// снимок+запись sessions.json по одному — поздний снимок не затирается ранним.
    persist_lock: Arc<Mutex<()>>,
    /// generation of the session list; watchers wait on it (`notify`, `wait_change`)
    changes: Arc<(Mutex<u64>, std::sync::Condvar)>,
    /// generation of project data clients cache (`SessionsUpdate::projects_gen`)
    projects_gen: Arc<AtomicU64>,
}

impl Registry {
    pub fn new(home: PathBuf) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            exits: Arc::default(),
            logs_dir: protoagent_core::paths::logs_dir(&home),
            home,
            shutdown: Arc::new(AtomicBool::new(false)),
            persist_lock: Arc::new(Mutex::new(())),
            changes: Arc::default(),
            projects_gen: Arc::default(),
        }
    }

    /// Something in the session list changed (status, a session added or removed, stats).
    pub fn notify(&self) {
        let (gen, cv) = &*self.changes;
        *gen.lock().unwrap() += 1;
        cv.notify_all();
    }

    pub fn generation(&self) -> u64 {
        *self.changes.0.lock().unwrap()
    }

    pub fn record_exit(&self, pid: i32, code: i32) {
        self.exits.0.lock().unwrap().insert(pid, code);
        self.exits.1.notify_all();
    }

    /// The exit code the reaper recorded for `pid`, waiting up to `timeout` for it.
    pub fn wait_exit(&self, pid: i32, timeout: std::time::Duration) -> Option<i32> {
        let (exits, cv) = &*self.exits;
        let exits = exits.lock().unwrap();
        let exits = cv
            .wait_timeout_while(exits, timeout, |e| !e.contains_key(&pid))
            .unwrap()
            .0;
        exits.get(&pid).copied()
    }

    /// Project data changed (an assignment file, artifacts, the session set): watchers reload.
    pub fn projects_changed(&self) {
        self.projects_gen.fetch_add(1, Ordering::SeqCst);
        self.notify();
    }

    pub fn projects_gen(&self) -> u64 {
        self.projects_gen.load(Ordering::SeqCst)
    }

    /// Waits until the generation moves past `seen` or `timeout` passes; returns the current one.
    pub fn wait_change(&self, seen: u64, timeout: std::time::Duration) -> u64 {
        let (gen, cv) = &*self.changes;
        let g = gen.lock().unwrap();
        *cv.wait_timeout_while(g, timeout, |g| *g == seen).unwrap().0
    }

    /// sessions.json (формат v1). Во время shutdown не пишется (см. `shutdown`).
    pub fn persist(&self) {
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        self.persist_now();
    }

    pub fn persist_now(&self) {
        // every change to the registry ends in a persist: watchers learn about it here
        self.projects_changed();
        let _guard = self.persist_lock.lock().unwrap();
        let mut infos: Vec<SessionInfo> = {
            let reg = self.sessions.lock().unwrap();
            reg.values().map(|s| s.snapshot()).collect()
        };
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        if let Ok(data) = serde_json::to_vec_pretty(&infos) {
            let _ = protoagent_core::paths::atomic_write(
                &protoagent_core::paths::sessions_file(&self.home),
                &data,
            );
        }
    }

    /// Sessions whose agent is running now.
    pub fn running(&self) -> usize {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .values()
            .filter(|s| s.info.lock().unwrap().status == Status::Running)
            .count()
    }

    pub fn health(&self, daemon_pid: i32) -> Health {
        // pids under the lock, /proc reads after: `Health` is the UI's latency ping, and
        // every `reg.get` waits on this lock
        let (sessions, pids): (usize, Vec<i32>) = {
            let sessions = self.sessions.lock().unwrap();
            let pids = sessions
                .values()
                .filter_map(|s| s.child.lock().unwrap().as_ref().map(|c| c.pid))
                .collect();
            (sessions.len(), pids)
        };
        let zombies = pids
            .into_iter()
            .filter(|&pid| protoagent_sys::proc_info(pid).is_some_and(|p| p.zombie))
            .count();
        let daemon_rss_kb = protoagent_sys::proc_info(daemon_pid).map_or(0, |p| p.rss_kb);
        Health {
            pid: daemon_pid,
            budget_mode: protoagent_core::budgets::mode_str().into(),
            sessions,
            zombies,
            daemon_rss_kb,
            halted: protoagent_core::paths::halted_file(&self.home).exists(),
        }
    }

    /// id разговора уже у другой сессии демона
    pub fn sid_taken(&self, sid: &str, except: &str) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .any(|s| s.name != except && s.info.lock().unwrap().agent_session_id == sid)
    }

    pub fn get(&self, name: &str) -> anyhow::Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| SessionNotFound(name.to_string()).into())
    }
}

/// `CSI < b ; x ; y M|m` with the wheel (64) or motion (32) bit set → the bytes after it.
fn skip_passive_mouse(data: &[u8]) -> Option<&[u8]> {
    let body = data.strip_prefix(b"\x1b[<")?;
    let end = body.iter().position(|&c| c == b'M' || c == b'm')?;
    let params = std::str::from_utf8(&body[..end]).ok()?;
    let button: u32 = params.split(';').next()?.parse().ok()?;
    (button & (64 | 32) != 0).then(|| &body[end + 1..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A subagent's permission prompt stays waiting through the main agent's `Stop`; a closing
    /// question is over at the next plain `Stop`; an answer closes either.
    #[test]
    fn an_open_prompt_outlives_the_turn() {
        let dir = std::env::temp_dir().join(format!("pa-prompt-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "s".into(),
            status: Status::Running,
            ..Default::default()
        };
        let s = Session::new("s", "claude", "claude", info, None, &dir);
        let waiting = |s: &Session| !s.info.lock().unwrap().waiting_since.is_empty();
        s.set_prompt("Claude needs your permission");
        s.end_turn("Cron tick, 13:11 UTC. Queue is full.");
        assert!(waiting(&s), "the prompt is still on screen");
        assert!(s.user_input(b"1"));
        assert!(!waiting(&s));
        s.end_turn("Merge it now?");
        assert!(waiting(&s), "a closing question waits");
        s.end_turn("Done.");
        assert!(!waiting(&s), "the next turn's plain reply ends it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pending_screen_is_built_from_the_log_once() {
        let dir = std::env::temp_dir().join(format!("pa-screen-pending-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let info = SessionInfo {
            name: "s".into(),
            workdir: dir.display().to_string(),
            ..Default::default()
        };
        let s = Session::new("s", "claude", "claude", info, None, &dir);
        s.log.lock().unwrap().append(b"hello from the log\r\n");
        s.screen_pending.store(true, Ordering::Relaxed);
        let text = |s: &Session| {
            let log = s.log.lock().unwrap();
            let rows = s.screen_locked(&log).styled_tail(5);
            rows.iter()
                .map(|l| l.iter().map(|g| g.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(text(&s).contains("hello from the log"));
        assert!(!s.screen_pending.load(Ordering::Relaxed));
        assert_eq!(text(&s).matches("hello").count(), 1, "the tail is fed once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_session_files_follow_the_assignment() {
        let info = SessionInfo {
            name: "ab12".into(),
            workdir: "/proj".into(),
            status: Status::Running,
            ..Default::default()
        };
        let s = Session::new(
            "ab12",
            "claude",
            "claude",
            info,
            None,
            std::path::Path::new("/logs"),
        );
        assert_eq!(s.workdir, PathBuf::from("/proj"));
        assert_eq!(
            s.extracted_path,
            PathBuf::from("/proj/.protoagent/assignments/ab12.extracted.json")
        );
        assert_eq!(
            s.stats_path,
            PathBuf::from("/proj/.protoagent/assignments/ab12.stats.json")
        );
        assert_eq!(s.status(), Status::Running);
        assert_eq!(s.out_bytes.load(Ordering::Relaxed), 0);
        assert!(s.child.lock().unwrap().is_none());
    }

    #[test]
    fn wheel_and_motion_are_passive_clicks_are_not() {
        assert_eq!(
            super::skip_passive_mouse(b"\x1b[<64;5;3Mx"),
            Some(&b"x"[..])
        );
        assert_eq!(super::skip_passive_mouse(b"\x1b[<65;5;3M"), Some(&b""[..]));
        assert_eq!(super::skip_passive_mouse(b"\x1b[<35;5;3M"), Some(&b""[..]));
        assert_eq!(super::skip_passive_mouse(b"\x1b[<0;5;3M"), None);
        assert_eq!(super::skip_passive_mouse(b"1"), None);
    }
}
