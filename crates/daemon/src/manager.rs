use crate::hub::{Hub, HubEvent};
use crate::log::RotatingLog;
use crate::pty::PtyChild;
use crate::registry::{Registry, Session, Status};
use protoagent_core::profiles::{load_all, Profile};
use protoagent_protocol::SessionInfo;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

pub struct Manager {
    pub reg: Registry,
    pub daemon_pid: i32,
    pub shutdown: Arc<std::sync::atomic::AtomicBool>,
}

impl Manager {
    pub fn new(home: PathBuf, daemon_pid: i32) -> Self {
        std::fs::create_dir_all(home.join("logs")).ok();
        let reg = Registry::new(home.join("logs"));
        let _ = &home;
        Self {
            reg,
            daemon_pid,
            shutdown: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn start_background_tasks(&self) {
        // Reaper: subreaper + waitpid(-1) — дети-агенты и внуки агентов.
        let reg = self.reg.clone();
        std::thread::Builder::new()
            .name("reaper".into())
            .spawn(move || {
                let any = nix::unistd::Pid::from_raw(-1);
                let flags = Some(nix::sys::wait::WaitPidFlag::WNOHANG);
                loop {
                    match nix::sys::wait::waitpid(any, flags) {
                        Ok(nix::sys::wait::WaitStatus::Exited(pid, code)) => {
                            reg.exits.lock().unwrap().insert(pid.as_raw(), code);
                        }
                        Ok(nix::sys::wait::WaitStatus::Signaled(pid, sig, _)) => {
                            reg.exits
                                .lock()
                                .unwrap()
                                .insert(pid.as_raw(), -(sig as i32));
                        }
                        Ok(_) => {}
                        Err(nix::errno::Errno::ECHILD) => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => {}
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            })
            .ok();

        // Watchdog: пики памяти, prune exits.
        let reg = self.reg.clone();
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || loop {
                {
                    let sessions = reg.sessions.lock().unwrap();
                    for s in sessions.values() {
                        if s.status() == Status::Running {
                            if let Some(c) = s.child.lock().unwrap().as_ref() {
                                if let Some(kb) = protoagent_core::stats::peak_rss_kb(c.pid) {
                                    s.peak_mem_kb.fetch_max(kb, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    let mut exits = reg.exits.lock().unwrap();
                    if exits.len() > 4096 {
                        exits.clear();
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
            })
            .ok();
    }

    fn resolve_profile(&self, workdir: &str, profile_name: &str) -> anyhow::Result<Profile> {
        let pd = PathBuf::from(workdir);
        let (profiles, warnings) = load_all(Some(&pd));
        for w in warnings {
            eprintln!("[daemon] profile warning: {w}");
        }
        profiles
            .into_iter()
            .find(|p| p.name == profile_name)
            .ok_or_else(|| anyhow::anyhow!("profile \"{profile_name}\" not found"))
    }

    /// Загрузка sessions.json (формат v1): всё running → stopped.
    pub fn load_persisted(&self) {
        let path = protoagent_core::paths::sessions_file();
        let Ok(data) = std::fs::read(&path) else {
            return;
        };
        let Ok(infos) = serde_json::from_slice::<Vec<SessionInfo>>(&data) else {
            return;
        };
        let mut reg = self.reg.sessions.lock().unwrap();
        for mut info in infos {
            if info.status == "running" {
                info.status = "stopped".into();
                info.exit_code = -1;
                info.pid = 0;
            }
            let assignment_id = info
                .assignment_id
                .clone()
                .unwrap_or_else(|| info.name.clone());
            let sdir = PathBuf::from(&info.workdir)
                .join(".protoagent")
                .join("assignments");
            let session = Session {
                name: assignment_id.clone(),
                profile_name: info.profile.clone().unwrap_or_default(),
                cmd: info.cmd.clone(),
                workdir: PathBuf::from(&info.workdir),
                env: BTreeMap::new(),
                info: Mutex::new(info),
                hub: Hub::new(),
                log: Mutex::new(RotatingLog::new(
                    self.reg.logs_dir.join(&assignment_id),
                    self.reg.logs_dir.clone(),
                )),
                child: Mutex::new(None),
                finalizing: std::sync::atomic::AtomicBool::new(false),
                user_stopped: std::sync::atomic::AtomicBool::new(false),
                out_bytes: std::sync::atomic::AtomicU64::new(0),
                peak_mem_kb: std::sync::atomic::AtomicU64::new(0),
                extracted_path: sdir.join(format!("{assignment_id}.extracted.json")),
                stats_path: sdir.join(format!("{assignment_id}.stats.json")),
            };
            reg.insert(session.name.clone(), Arc::new(session));
        }
    }

    pub fn persist(&self) {
        let infos: Vec<SessionInfo> = {
            let reg = self.reg.sessions.lock().unwrap();
            let mut v: Vec<SessionInfo> = reg.values().map(|s| s.snapshot()).collect();
            v.sort_by(|a, b| a.name.cmp(&b.name));
            v
        };
        if let Ok(data) = serde_json::to_vec_pretty(&infos) {
            let _ = protoagent_core::paths::atomic_write(
                &protoagent_core::paths::sessions_file(),
                &data,
            );
        }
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

    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        _session_id: Option<String>,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        if self.reg.get(name).is_ok() {
            anyhow::bail!("session \"{name}\" already exists");
        }
        let profile = self.resolve_profile(workdir, profile_name)?;
        // Discovery session id делает КЛИЕНТ после запуска (результат уходит в
        // assignment). Демон просто запускает процесс.
        self.spawn_session(name, &profile, workdir, "", env)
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
        match self.reg.get(name) {
            Ok(s) => {
                if s.status() == Status::Running {
                    return Ok(s.snapshot());
                }
                let profile = self.resolve_profile(workdir, profile_name)?;
                let stored_sid = {
                    let info = s.info.lock().unwrap();
                    info.cmd
                        .rsplit_once("--session ")
                        .map(|(_, rest)| rest.split_whitespace().next().unwrap_or("").to_string())
                        .unwrap_or_default()
                };
                let sid = match session_id {
                    Some(x) if !x.is_empty() => x,
                    _ => stored_sid,
                };
                self.spawn_session(name, &profile, workdir, &sid, env)
            }
            Err(_) => self.create(name, profile_name, workdir, session_id, env),
        }
    }

    fn spawn_session(
        &self,
        name: &str,
        profile: &Profile,
        workdir: &str,
        session_id: &str,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        if let Ok(s) = self.reg.get(name) {
            if s.status() == Status::Running {
                anyhow::bail!("session \"{name}\" already running");
            }
        }

        let mut cmdline = if session_id.is_empty() {
            profile.launch_cmd()
        } else {
            profile.resume_cmd(session_id)
        };
        // бюджеты профиля (4.5.2): обёртка systemd-run/prlimit
        cmdline = protoagent_core::budgets::wrap_command(&cmdline, &profile.budgets);

        let mut merged_env: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in &profile.env {
            merged_env.insert(k.clone(), v.clone());
        }
        for (k, v) in env {
            merged_env.insert(k, v);
        }

        let sdir = self.session_dir(workdir);
        let child = PtyChild::spawn(&cmdline, workdir, &merged_env, 80, 24)?;

        let session = Arc::new(Session {
            name: name.to_string(),
            profile_name: profile.name.clone(),
            cmd: cmdline.clone(),
            workdir: PathBuf::from(workdir),
            env: merged_env,
            info: Mutex::new(SessionInfo {
                id: protoagent_core::store::new_id(),
                name: name.to_string(),
                cmd: cmdline.clone(),
                workdir: workdir.to_string(),
                status: "running".into(),
                exit_code: 0,
                pid: child.pid,
                started_at: protoagent_protocol::now_rfc3339(),
                finished_at: String::new(),
                profile: Some(profile.name.clone()),
                assignment_id: Some(name.to_string()),
            }),
            hub: Hub::new(),
            log: Mutex::new(RotatingLog::new(
                self.reg.logs_dir.join(name),
                self.reg.logs_dir.clone(),
            )),
            child: Mutex::new(Some(child)),
            finalizing: std::sync::atomic::AtomicBool::new(false),
            user_stopped: std::sync::atomic::AtomicBool::new(false),
            out_bytes: std::sync::atomic::AtomicU64::new(0),
            peak_mem_kb: std::sync::atomic::AtomicU64::new(0),
            extracted_path: sdir.join(format!("{name}.extracted.json")),
            stats_path: sdir.join(format!("{name}.stats.json")),
        });

        // Reader: PTY → лог/hub/экстракция; EOF → финализация.
        if let Some(child) = session.child.lock().unwrap().as_ref() {
            let session = Arc::clone(&session);
            let exits = self.reg.exits.clone();
            let mut extractor = match protoagent_core::extract::Extractor::load(
                session.extracted_path.clone(),
                &profile.extract,
            ) {
                Ok(e) => e,
                Err(_) => {
                    protoagent_core::extract::Extractor::disabled(session.extracted_path.clone())
                }
            };
            let mut reader = child.take_reader()?;
            let pid = child.pid;
            std::thread::Builder::new()
                .name(format!("out-{name}"))
                .spawn(move || {
                    let mut buf = [0u8; 8192];
                    let mut since_flush = std::time::Instant::now();
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                session.out_bytes.fetch_add(n as u64, Ordering::Relaxed);
                                session.log.lock().unwrap().append(&buf[..n]);
                                session.hub.broadcast(&HubEvent::Output(buf[..n].to_vec()));
                                extractor.feed(&buf[..n]);
                                if since_flush.elapsed() > Duration::from_secs(5) {
                                    let _ = extractor.flush();
                                    since_flush = std::time::Instant::now();
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let _ = extractor.flush();
                    let code = wait_exit_code(&exits, pid, 1500);
                    session.finalize(code);
                })
                .ok();
        }

        self.reg
            .sessions
            .lock()
            .unwrap()
            .insert(name.to_string(), Arc::clone(&session));
        self.persist();
        Ok(session.snapshot())
    }

    pub fn stop(&self, name: &str) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        let child = s
            .child
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("session \"{name}\" is not running"))?;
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
            let _ = std::fs::rename(
                self.reg.logs_dir.join(format!("{name}.log")),
                self.reg.logs_dir.join(format!("{name}.log.deleted")),
            );
        }
        self.reg.sessions.lock().unwrap().remove(name);
        self.persist();
        Ok(())
    }

    pub fn session_write(&self, name: &str, data: &[u8]) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        let child = s
            .child
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("session \"{name}\" is not running"))?;
        Ok(child.write(data)?)
    }

    pub fn session_resize(&self, name: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        let child = s
            .child
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("session \"{name}\" is not running"))?;
        child.resize(cols, rows)
    }

    pub fn artifacts(&self, name: &str) -> anyhow::Result<serde_json::Value> {
        let s = self.reg.get(name)?;
        let data = std::fs::read(&s.extracted_path).unwrap_or_else(|_| b"[]".to_vec());
        Ok(serde_json::from_slice(&data).unwrap_or(serde_json::json!([])))
    }

    pub fn signal(&self, name: &str, sig: i32) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        let child = s
            .child
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("session \"{name}\" is not running"))?;
        if s.status() == Status::Running {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(child.pid),
                nix::sys::signal::Signal::try_from(sig).unwrap_or(nix::sys::signal::SIGTERM),
            );
        }
        Ok(())
    }

    /// Хвост лога с cursor-оффсетом: None = оффсет протух (нужен полный tail).
    pub fn log_since(&self, name: &str, after_off: u64) -> anyhow::Result<(Option<Vec<u8>>, u64)> {
        let s = self.reg.get(name)?;
        let log = s.log.lock().unwrap();
        let total = log.total_len();
        if after_off == 0 {
            return Ok((Some(log.tail(512 * 1024)), total));
        }
        if after_off > total {
            // лог ротировался/пересоздан — курсор протух
            return Ok((None, total));
        }
        // читаем активный файл с оффсета
        let active = self.reg.logs_dir.join(format!("{name}.log"));
        let mut f = std::fs::File::open(&active)?;
        use std::io::{Read, Seek, SeekFrom};
        f.seek(SeekFrom::Start(after_off))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        Ok((Some(buf), total))
    }

    pub fn restart(&self, name: &str, profile_override: Option<String>) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        if s.status() == Status::Running {
            let _ = self.stop(name);
        }
        let profile_name = profile_override.unwrap_or_else(|| s.profile_name.clone());
        let workdir = s.workdir.to_string_lossy().to_string();
        let sid = {
            let info = s.info.lock().unwrap();
            info.cmd
                .rsplit_once("--session ")
                .map(|(_, rest)| rest.split_whitespace().next().unwrap_or("").to_string())
                .unwrap_or_default()
        };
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

fn wait_exit_code(
    exits: &std::sync::Arc<std::sync::Mutex<std::collections::HashMap<i32, i32>>>,
    pid: i32,
    timeout_ms: u64,
) -> i32 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        if let Some(code) = exits.lock().unwrap().get(&pid) {
            return *code;
        }
        if std::time::Instant::now() > deadline {
            return -1;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
