//! `Manager` and its public API: create/ensure/fork, stop/restart, persistence.
//! Lifecycle pieces live in `spawn`, `reader` and `watchdog`.

use crate::hub::HubEvent;
use crate::pty::PtyChild;
use crate::registry::{Registry, Session, Status};
use protoagent_core::profiles::{load_all, Profile};
use protoagent_core::store::Assignment;
use protoagent_protocol::{NotifyKind, SessionInfo};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

mod reader;
mod spawn;
mod watchdog;

/// Pids of children spawned by `output()`; the reaper leaves them to that function's own wait.
/// Held across spawn + insert, so any zombie the reaper peeks at is already registered.
static OWN: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());

/// `Command::output()` whose child the subreaper's reaper thread does not steal (which would
/// fail the wait with ECHILD). Every short-lived child of the daemon process goes through here.
pub fn output(cmd: &mut Command) -> std::io::Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = {
        let mut own = OWN.lock().unwrap();
        let child = cmd.spawn()?;
        own.insert(child.id() as i32);
        child
    };
    let pid = child.id() as i32;
    let out = child.wait_with_output();
    OWN.lock().unwrap().remove(&pid);
    out
}

pub struct Manager {
    pub reg: Registry,
    pub daemon_pid: i32,
    pub shutdown: Arc<std::sync::atomic::AtomicBool>,
    /// check-then-spawn в create/ensure атомарен: два open (UI+CLI) ≠ два агента.
    spawn_lock: Mutex<()>,
    /// read-modify-write of assignment files, one at a time (`assignments.rs`, discovery)
    pub(crate) assign_lock: Arc<Mutex<()>>,
    /// GitHub poller: this node's token, cache and intervals (`Request::Github`)
    pub github: Mutex<protoagent_core::github::Poller>,
    /// queue of the pipeline engine thread (`pipelines.rs`)
    pub(crate) engine: crate::pipelines::Queue,
}

impl Manager {
    pub fn new(home: PathBuf, daemon_pid: i32) -> Self {
        let reg = Registry::new(home);
        std::fs::create_dir_all(&reg.logs_dir).ok();
        Self {
            shutdown: Arc::clone(&reg.shutdown),
            reg,
            daemon_pid,
            spawn_lock: Mutex::new(()),
            assign_lock: Arc::default(),
            github: Mutex::default(),
            engine: Default::default(),
        }
    }

    pub fn start_background_tasks(&self) {
        self.spawn_reaper();
        self.spawn_watchdog();
    }

    pub(crate) fn resolve_profile(
        &self,
        workdir: &str,
        profile_name: &str,
    ) -> anyhow::Result<Profile> {
        let pd = PathBuf::from(workdir);
        let (profiles, warnings) = load_all(&self.reg.home, Some(&pd));
        for w in warnings {
            eprintln!("[daemon] profile warning: {w}");
        }
        profiles
            .into_iter()
            .find(|p| p.name == profile_name)
            .ok_or_else(|| anyhow::anyhow!("profile \"{profile_name}\" not found"))
    }

    /// Загрузка sessions.json (формат v1): всё running → stopped.
    /// Возвращает имена сессий, которые были running (кандидаты resume-on-start).
    pub fn load_persisted(&self) -> Vec<String> {
        let path = protoagent_core::paths::sessions_file(&self.reg.home);
        let Some(infos) = protoagent_core::paths::read_json_or_set_aside::<Vec<SessionInfo>>(&path)
        else {
            return Vec::new();
        };
        let mut was_running = Vec::new();
        let mut reg = self.reg.sessions.lock().unwrap();
        for mut info in infos {
            if info.status == Status::Running {
                was_running.push(info.assignment_id.clone().unwrap_or(info.name.clone()));
                info.status = Status::Stopped;
                info.exit_code = -1;
                info.pid = 0;
            }
            let assignment_id = info
                .assignment_id
                .clone()
                .unwrap_or_else(|| info.name.clone());
            let profile = info.profile.clone().unwrap_or_default();
            let cmd = info.cmd.clone();
            let logs = self.reg.logs_dir.clone();
            let session = Session::new(
                &assignment_id,
                &profile,
                &cmd,
                BTreeMap::new(),
                info,
                None,
                &logs,
            );
            // a stopped session shows its last screen: rebuild it once from the log tail
            {
                let tail = session.log.lock().unwrap().tail(512 * 1024);
                session.screen.lock().unwrap().feed(&tail);
            }
            reg.insert(session.name.clone(), Arc::new(session));
        }
        was_running
    }

    /// resume-on-start (PLAN 4.5.5): сессии, которые были running при падении
    /// или остановке демона, поднимаются тем же session id. Политика —
    /// `PROTOAGENT_RESUME_ON_START=manual` отключает.
    pub fn resume_on_start(&self, names: &[String]) {
        if std::env::var("PROTOAGENT_RESUME_ON_START").as_deref() == Ok("manual") {
            return;
        }
        for name in names {
            let Ok(s) = self.reg.get(name) else { continue };
            let info = s.snapshot();
            // задание — источник правды: удалено → не поднимаем; id берём оттуда,
            // если демон его не знал (sessions.json от старых версий)
            let file = PathBuf::from(&info.workdir)
                .join(".protoagent/assignments")
                .join(format!("{name}.json"));
            let Some(a) = std::fs::read(&file).ok().and_then(|d| {
                serde_json::from_slice::<protoagent_core::store::Assignment>(&d).ok()
            }) else {
                eprintln!("[daemon] resume {name}: assignment file gone, skipped");
                continue;
            };
            if !a.run.is_empty() {
                continue; // a pipeline step: the engine brings it back
            }
            let sid = Some(info.agent_session_id)
                .filter(|x| !x.is_empty())
                .unwrap_or(a.agent_session_id);
            let profile = info.profile.clone().unwrap_or(a.agent);
            match self.ensure(name, &profile, &info.workdir, Some(sid), BTreeMap::new()) {
                Ok(_) => eprintln!("[daemon] resumed {name} ({profile})"),
                Err(e) => eprintln!("[daemon] resume {name}: {e:#}"),
            }
        }
    }

    pub fn persist(&self) {
        self.reg.persist();
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        let reg = self.reg.sessions.lock().unwrap();
        let mut v: Vec<SessionInfo> = reg.values().map(|s| s.snapshot()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn session_dir(&self, workdir: &str) -> PathBuf {
        PathBuf::from(workdir)
            .join(".protoagent")
            .join("assignments")
    }

    pub fn create(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        session_id: Option<String>,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        let _guard = self.spawn_lock.lock().unwrap();
        self.create_locked(name, profile_name, workdir, session_id, env)
    }

    fn create_locked(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        session_id: Option<String>,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        if self.reg.get(name).is_ok() {
            anyhow::bail!("session \"{name}\" already exists");
        }
        let profile = self.resolve_profile(workdir, profile_name)?;
        // id назначает профиль (claude --session-id) или клиент находит его
        // discovery после запуска; в ответе — agent_session_id, если известен.
        let sid = session_id.unwrap_or_default();
        self.spawn_session(name, &profile, workdir, &sid, env, None)
    }

    /// Идемпотентный запуск: running → ок; stopped → рестарт без потери лога.
    pub fn ensure(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        session_id: Option<String>,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        let _guard = self.spawn_lock.lock().unwrap();
        match self.reg.get(name) {
            Ok(s) => {
                if s.status() == Status::Running {
                    return Ok(s.snapshot());
                }
                let profile = self.resolve_profile(workdir, profile_name)?;
                let sid = match session_id {
                    Some(x) if !x.is_empty() => x,
                    _ => s.snapshot().agent_session_id,
                };
                self.spawn_session(name, &profile, workdir, &sid, env, None)
            }
            Err(_) => self.create_locked(name, profile_name, workdir, session_id, env),
        }
    }

    /// Форк разговора `from` в новую сессию `name` (уже есть — обычный ensure:
    /// после первого запуска у форка свой id, его нашёл discovery).
    pub fn fork(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        from: &str,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        if self.reg.get(name).is_ok() {
            return self.ensure(name, profile_name, workdir, None, env);
        }
        let _guard = self.spawn_lock.lock().unwrap();
        let profile = self.resolve_profile(workdir, profile_name)?;
        self.spawn_session(name, &profile, workdir, "", env, Some(from))
    }

    /// The session and its live process, or an error if it is not running.
    fn running_child(&self, name: &str) -> anyhow::Result<(Arc<Session>, Arc<PtyChild>)> {
        let s = self.reg.get(name)?;
        let child = s.child.lock().unwrap().clone();
        let child = child.ok_or_else(|| anyhow::anyhow!("session \"{name}\" is not running"))?;
        Ok((s, child))
    }

    pub fn stop(&self, name: &str) -> anyhow::Result<()> {
        let (s, child) = self.running_child(name)?;
        s.user_stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        child.terminate();
        wait_done(&child, Duration::from_secs(5));
        if !child.done.load(Ordering::SeqCst) {
            child.kill();
            wait_done(&child, Duration::from_secs(3));
        }
        Ok(())
    }

    pub fn delete(&self, name: &str) -> anyhow::Result<()> {
        if let Ok(s) = self.reg.get(name) {
            if s.status() == Status::Running {
                let _ = self.stop(name);
            }
        }
        for p in protoagent_core::paths::session_logs(&self.reg.logs_dir, name) {
            let _ = std::fs::remove_file(p);
        }
        self.reg.sessions.lock().unwrap().remove(name);
        self.persist();
        Ok(())
    }

    pub fn session_write(&self, name: &str, data: &[u8]) -> anyhow::Result<()> {
        let (s, child) = self.running_child(name)?;
        child.write(data)?;
        if s.user_input(data) {
            self.reg.notify();
        }
        Ok(())
    }

    /// An agent hook says the session waits for the user, or no longer does.
    pub fn notify(&self, name: &str, kind: NotifyKind, message: &str) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        eprintln!("[state] {name}: hook {kind:?} {message:.80?}");
        let changed = match kind {
            NotifyKind::Wait => s.set_waiting(Some(message)),
            NotifyKind::Stop => {
                s.set_idle(true) | s.set_waiting(crate::registry::closing_question(message))
            }
            NotifyKind::Clear => s.set_idle(false) | s.set_waiting(None),
        };
        if changed {
            self.reg.notify();
        }
        Ok(())
    }

    pub fn session_resize(&self, name: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.running_child(name)?.0.resize(cols, rows)
    }

    pub fn artifacts(&self, name: &str) -> anyhow::Result<serde_json::Value> {
        let s = self.reg.get(name)?;
        let data = std::fs::read(&s.extracted_path).unwrap_or_else(|_| b"[]".to_vec());
        Ok(serde_json::from_slice(&data).unwrap_or(serde_json::json!([])))
    }

    pub fn signal(&self, name: &str, sig: i32) -> anyhow::Result<()> {
        let (s, child) = self.running_child(name)?;
        if s.status() == Status::Running {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(child.pid),
                nix::sys::signal::Signal::try_from(sig).unwrap_or(nix::sys::signal::SIGTERM),
            );
        }
        Ok(())
    }

    pub fn restart(&self, name: &str, profile_override: Option<String>) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        if s.status() == Status::Running {
            let _ = self.stop(name);
        }
        let profile_name = profile_override.unwrap_or_else(|| s.profile_name.clone());
        let workdir = s.workdir.to_string_lossy().to_string();
        let sid = s.snapshot().agent_session_id;
        self.ensure(name, &profile_name, &workdir, Some(sid), BTreeMap::new())
            .map(|_| ())
    }
}

fn wait_done(child: &Arc<PtyChild>, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if child.done.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
