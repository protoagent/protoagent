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
        }
    }

    pub fn start_background_tasks(&self) {
        self.spawn_reaper();
        self.spawn_watchdog();
    }

    /// Reaper: subreaper + waitpid(-1) — дети-агенты и внуки агентов.
    /// Блокирующий: спит, пока кто-то не завершится (опрос будил демон 50 раз/с впустую).
    fn spawn_reaper(&self) {
        let reg = self.reg.clone();
        std::thread::Builder::new()
            .name("reaper".into())
            .spawn(move || {
                use nix::sys::wait::{waitpid, WaitStatus};
                use nix::unistd::Pid;
                loop {
                    // Peek without reaping; children of `output()` are left to its own wait.
                    let exited = match protoagent_sys::peek_exited() {
                        Ok(Some(pid)) if OWN.lock().unwrap().contains(&pid) => {
                            std::thread::sleep(Duration::from_millis(5));
                            None
                        }
                        Ok(Some(pid)) => match waitpid(Pid::from_raw(pid), None) {
                            Ok(WaitStatus::Exited(pid, code)) => Some((pid, code)),
                            Ok(WaitStatus::Signaled(pid, sig, _)) => Some((pid, -(sig as i32))),
                            _ => None,
                        },
                        Ok(None) => None,
                        // детей нет — ждать нечего; waitpid вернётся сразу, поэтому спим.
                        // 500 мс < таймаута wait_exit_code (1500 мс)
                        Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                            std::thread::sleep(Duration::from_millis(500));
                            None
                        }
                        Err(_) => None,
                    };
                    let Some((pid, code)) = exited else { continue };
                    reg.exits.lock().unwrap().insert(pid.as_raw(), code);
                    // The session leader is gone but its children may still hold the PTY open
                    // (those that ignore SIGHUP: MCP and dev servers): the reader never sees
                    // EOF and the session would stay "running" forever. Same as stop():
                    // SIGTERM the group, SIGKILL whatever is left a second later.
                    let leader = reg.sessions.lock().unwrap().values().find_map(|s| {
                        s.child
                            .lock()
                            .unwrap()
                            .clone()
                            .filter(|c| c.pid == pid.as_raw())
                    });
                    if let Some(child) = leader {
                        child.terminate();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_secs(1));
                            child.kill();
                        });
                    }
                }
            })
            .ok();
    }

    /// Watchdog: пики памяти, prune exits.
    fn spawn_watchdog(&self) {
        let reg = self.reg.clone();
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || {
                for tick in 0u64..=u64::MAX {
                    let mut tmp_jobs = Vec::new();
                    let mut sub_jobs = Vec::new();
                    {
                        // дерево процессов сессии, а не только `sh -c` (агент — его ребёнок);
                        // обход всех процессов (~100 мс/с при сотнях) — только для сессий без scope
                        let mut usage = None;
                        let sessions = reg.sessions.lock().unwrap();
                        for s in sessions.values() {
                            if s.status() != Status::Running {
                                continue;
                            }
                            // child отпускаем до info: set_status берёт их в обратном порядке
                            let Some(pid) = s.child.lock().unwrap().as_ref().map(|c| c.pid) else {
                                continue;
                            };
                            // своя cgroup точнее sid: setsid-потомки и tmpfs; иначе — по sid
                            let scope = protoagent_core::stats::own_scope(pid);
                            let u = scope
                                .as_deref()
                                .and_then(protoagent_core::stats::cgroup_usage)
                                .unwrap_or_else(|| {
                                    usage
                                        .get_or_insert_with(
                                            protoagent_core::stats::usage_by_session,
                                        )
                                        .get(&pid)
                                        .copied()
                                        .unwrap_or_default()
                                });
                            s.rss_kb.store(u.rss_kb, Ordering::Relaxed);
                            s.pids.store(u.pids, Ordering::Relaxed);
                            s.peak_mem_kb.fetch_max(u.rss_kb, Ordering::Relaxed);
                            // max: процесс, умерший без reap, уносит свои тики/байты
                            let prev = s.cpu_ms.fetch_max(u.cpu_ms, Ordering::Relaxed);
                            // тик раз в секунду: Δмс/10 = % ядра
                            s.cpu_pct
                                .store(u.cpu_ms.saturating_sub(prev) / 10, Ordering::Relaxed);
                            s.disk_read.fetch_max(u.disk_read, Ordering::Relaxed);
                            s.disk_write.fetch_max(u.disk_write, Ordering::Relaxed);
                            let mut info = s.info.lock().unwrap();
                            info.shmem_kb = u.shmem_kb;
                            info.scope = scope.map(|p| p.display().to_string()).unwrap_or_default();
                            // обход дерева дорогой — раз в 10 с и без блокировок
                            if tick % 10 == 0 && !info.agent_session_id.is_empty() {
                                let dir = protoagent_core::stats::claude_tmp_dir(
                                    &info.workdir,
                                    &info.agent_session_id,
                                );
                                tmp_jobs.push((s.clone(), dir));
                            }
                            // a readdir of a few files; every 2 s keeps "active" (10 s window) fresh
                            if tick % 2 == 0 && !info.agent_session_id.is_empty() {
                                let dir = protoagent_core::stats::claude_subagents_dir(
                                    &info.workdir,
                                    &info.agent_session_id,
                                );
                                sub_jobs.push((s.clone(), dir));
                            }
                        }
                        let mut exits = reg.exits.lock().unwrap();
                        if exits.len() > 4096 {
                            exits.clear();
                        }
                    }
                    for (s, dir) in tmp_jobs {
                        if dir.is_dir() {
                            let n = protoagent_core::stats::dir_size(&dir);
                            let mut info = s.info.lock().unwrap();
                            info.tmp_bytes = n;
                            info.tmp_dir = dir.display().to_string();
                        }
                    }
                    for (s, dir) in sub_jobs {
                        let (total, active) =
                            protoagent_core::stats::subagent_counts(&dir, Duration::from_secs(10));
                        let mut info = s.info.lock().unwrap();
                        info.subagents_total = total;
                        info.subagents_active = active;
                    }
                    // fresh stats for watchers (they send only if the list actually changed)
                    reg.notify();
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
            .ok();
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

    fn spawn_session(
        &self,
        name: &str,
        profile: &Profile,
        workdir: &str,
        session_id: &str,
        env: BTreeMap<String, String>,
        fork_from: Option<&str>,
    ) -> anyhow::Result<SessionInfo> {
        if let Ok(s) = self.reg.get(name) {
            if s.status() == Status::Running {
                anyhow::bail!("session \"{name}\" already running");
            }
        }

        let assignment = std::fs::read(self.session_dir(workdir).join(format!("{name}.json")))
            .ok()
            .and_then(|d| serde_json::from_slice::<Assignment>(&d).ok());
        // `workdir` keys the assignment file; the agent (and its conversation store) lives in cwd
        let cwd = assignment
            .as_ref()
            .map_or(workdir.to_string(), |a| a.cwd().to_string());
        let (session_id, cmdline) =
            build_command(profile, session_id, fork_from, assignment.as_ref(), |sid| {
                protoagent_core::detect::session_exists(profile, &cwd, sid)
            })?;

        let mut merged_env: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in &profile.env {
            merged_env.insert(k.clone(), v.clone());
        }
        for (k, v) in env {
            merged_env.insert(k, v);
        }
        // agent hooks (`protoagent notify`) report for this session, to this daemon: its home
        // need not be the one the env names (a test's Manager)
        merged_env.insert("PROTOAGENT_SESSION".into(), name.to_string());
        merged_env.insert(
            "PROTOAGENT_HOME".into(),
            self.reg.home.to_string_lossy().into_owned(),
        );

        // id неизвестен и профиль его не назначает (opencode) — снимок до запуска
        let discover_from = session_id
            .is_empty()
            .then(|| protoagent_core::detect::snapshot(profile, &cwd))
            .filter(|_| profile.detect.kind != protoagent_core::profiles::DetectKind::None);
        let child = PtyChild::spawn(&cmdline, &cwd, &merged_env, 80, 24)?;

        let info = SessionInfo {
            id: protoagent_core::store::new_id(),
            name: name.to_string(),
            cmd: cmdline.clone(),
            workdir: workdir.to_string(),
            status: Status::Running,
            idle: crate::registry::reports_turns(&cmdline),
            exit_code: 0,
            pid: child.pid,
            started_at: protoagent_protocol::now_rfc3339(),
            finished_at: String::new(),
            profile: Some(profile.name.clone()),
            assignment_id: Some(name.to_string()),
            agent_session_id: session_id.clone(),
            mem_limit: session_budgets(profile, assignment.as_ref())
                .memory_max
                .filter(|m| protoagent_core::budgets::parse_size(m).is_some())
                .unwrap_or_default(),
            ..Default::default()
        };
        let session = Arc::new(Session::new(
            name,
            &profile.name,
            &cmdline,
            merged_env,
            info,
            Some(child),
            &self.reg.logs_dir,
        ));

        if let Some(child) = session.child.lock().unwrap().as_ref() {
            self.spawn_reader(&session, child, profile)?;
        }

        self.reg
            .sessions
            .lock()
            .unwrap()
            .insert(name.to_string(), Arc::clone(&session));
        self.persist();
        if let Some(marker) = discover_from {
            self.spawn_discovery(&session, profile.clone(), marker, cwd);
        }
        Ok(session.snapshot())
    }

    /// Reader: PTY → лог/hub/экстракция; EOF → финализация.
    fn spawn_reader(
        &self,
        session: &Arc<Session>,
        child: &PtyChild,
        profile: &Profile,
    ) -> anyhow::Result<()> {
        let session = Arc::clone(session);
        let reg = self.reg.clone();
        let exits = self.reg.exits.clone();
        let mut extractor = match protoagent_core::extract::Extractor::load(
            session.extracted_path.clone(),
            &profile.extract,
        ) {
            Ok(e) => e,
            Err(_) => protoagent_core::extract::Extractor::disabled(session.extracted_path.clone()),
        };
        let mut reader = child.take_reader()?;
        let pid = child.pid;
        std::thread::Builder::new()
            .name(format!("out-{}", session.name))
            .spawn(move || {
                // гиперссылки старой истории: TUI перерисует их, только когда до них
                // домотают, — один раз собираем из сохранённого лога сессии
                if !extractor.artifacts().iter().any(|a| a.hyper) {
                    let old = session.log.lock().unwrap().tail(16 << 20);
                    for chunk in old.chunks(64 << 10) {
                        extractor.feed(chunk);
                    }
                    let _ = extractor.flush();
                }
                let mut buf = [0u8; 8192];
                let mut since_flush = std::time::Instant::now();
                let mut osc = protoagent_core::extract::OscNotify::default();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            session.out_bytes.fetch_add(n as u64, Ordering::Relaxed);
                            let bell = {
                                // лог и broadcast под одним локом: attach читает
                                // хвост и подписывается атомарно — без дыр и дублей
                                let mut log = session.log.lock().unwrap();
                                log.append(&buf[..n]);
                                let mut screen = session.screen.lock().unwrap();
                                screen.feed(&buf[..n]);
                                session.hub.broadcast(&HubEvent::Output(buf[..n].to_vec()));
                                screen.take_bell()
                            };
                            let note = osc.feed(&buf[..n]);
                            // between turns a bell only says the turn ended, the hook knows more
                            if (bell || note.is_some())
                                && !session.snapshot().idle
                                && session.set_waiting(Some(note.as_deref().unwrap_or("")))
                            {
                                eprintln!(
                                    "[state] {}: waiting by {}",
                                    session.name,
                                    if bell { "BEL" } else { "OSC notification" }
                                );
                                reg.notify();
                            }
                            let added = extractor.feed(&buf[..n]);
                            if added || since_flush.elapsed() > Duration::from_secs(5) {
                                let _ = extractor.flush();
                                since_flush = std::time::Instant::now();
                            }
                            if added {
                                reg.projects_changed();
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = extractor.flush();
                let code = wait_exit_code(&exits, pid, 1500);
                let started = session.snapshot().started_at;
                session.finalize(code);
                reg.persist(); // stopped/failed не поднимаются при следующем старте
                let _ = protoagent_core::stats::append_run(
                    &session.stats_path,
                    &protoagent_core::stats::Run {
                        started,
                        finished: protoagent_protocol::now_rfc3339(),
                        exit_code: code,
                        peak_mem_kb: session.peak_mem_kb.load(Ordering::Relaxed),
                        out_bytes: session.out_bytes.load(Ordering::Relaxed),
                        cpu_ms: session.cpu_ms.load(Ordering::Relaxed),
                        reason: session.status().as_str().into(),
                    },
                );
            })
            .ok();
        Ok(())
    }

    /// Discovery session id в фоне (для всех клиентов и для resume-on-start).
    /// Агент может завести сессию только после первого запроса — ждём до 10 мин.
    /// Найденный id → в сессию (sessions.json) и в файл задания.
    fn spawn_discovery(
        &self,
        session: &Arc<Session>,
        profile: Profile,
        marker: protoagent_core::detect::Marker,
        cwd: String,
    ) {
        let session = Arc::clone(session);
        let reg = self.reg.clone();
        let mgr_assign_lock = Arc::clone(&self.assign_lock);
        std::thread::Builder::new()
            .name(format!("discover-{}", session.name))
            .spawn(move || {
                let workdir = session.workdir.to_string_lossy().to_string();
                let deadline = std::time::Instant::now() + Duration::from_secs(600);
                let store = protoagent_core::store::Store::open_in(&reg.home, &workdir).ok();
                let mut marker = marker;
                // новый файл может оказаться разговором параллельного запуска —
                // такой id пропускаем и ищем дальше
                let sid = loop {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    let Ok(sid) = protoagent_core::detect::discover(&profile, &cwd, &marker, left)
                    else {
                        return;
                    };
                    let taken = reg.sid_taken(&sid, &session.name)
                        || store.as_ref().is_some_and(|st| {
                            st.list().unwrap_or_default().iter().any(|o| {
                                o.agent_session_id == sid
                                    && o.id != session.name
                                    && o.name != session.name
                            })
                        });
                    if !taken {
                        break sid;
                    }
                    marker.known.push(sid);
                };
                // сессию за это время могли пересоздать (ensure) — пишем в актуальную
                if let Ok(cur) = reg.get(&session.name) {
                    cur.info.lock().unwrap().agent_session_id = sid.clone();
                }
                reg.persist();
                if let Some(store) = store {
                    let _guard = mgr_assign_lock.lock().unwrap();
                    if let Ok(mut a) = store.get(&session.name) {
                        if a.agent_session_id.is_empty() {
                            a.agent_session_id = sid;
                            let _ = store.save(&a);
                            reg.projects_changed();
                        }
                    }
                }
            })
            .ok();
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

/// The command line of a session start and the agent session id it runs under (empty: not
/// known yet, discovery finds it). Pure: `session_exists` answers whether the agent has saved
/// that session, so no PTY or agent files are needed to test it.
fn build_command(
    profile: &Profile,
    session_id: &str,
    fork_from: Option<&str>,
    assignment: Option<&Assignment>,
    session_exists: impl Fn(&str) -> bool,
) -> anyhow::Result<(String, String)> {
    let (session_id, mut cmdline, fresh) = match fork_from {
        // форк: новый id даст агент, его найдёт discovery
        Some(from) => (
            String::new(),
            profile.fork_cmd(from).ok_or_else(|| {
                anyhow::anyhow!("profile \"{}\" cannot fork sessions", profile.name)
            })?,
            false,
        ),
        None => {
            let sid = match session_id {
                "" => profile.preassigned_id().unwrap_or_default(),
                sid => sid.to_string(),
            };
            // resume только если агент успел сохранить сессию: назначенный заранее
            // id без единого сообщения ещё не существует → обычный launch с тем же id
            let resume = !sid.is_empty() && session_exists(&sid);
            let cmd = if resume {
                profile.resume_cmd(&sid)
            } else {
                profile.launch_cmd(&sid)
            };
            (sid, cmd, !resume)
        }
    };
    // настройки запуска из задания (модель, effort, prompt) — до обёртки бюджетов
    if let Some(a) = assignment {
        cmdline += &a.cmd_suffix(fresh);
    }
    // бюджеты профиля (4.5.2): обёртка systemd-run/prlimit
    cmdline =
        protoagent_core::budgets::wrap_command(&cmdline, &session_budgets(profile, assignment));
    Ok((session_id, cmdline))
}

/// The profile's budgets with the session's own memory limit, if it has one. The profile's
/// `memory_high` goes with it: it could exceed the new limit.
fn session_budgets(
    profile: &Profile,
    assignment: Option<&Assignment>,
) -> protoagent_core::profiles::Budgets {
    let mut budgets = profile.budgets.clone();
    if let Some(a) = assignment.filter(|a| !a.mem_max.is_empty()) {
        budgets.memory_max = Some(a.mem_max.clone());
        budgets.memory_high = None;
    }
    budgets
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::budgets::wrap_command;
    use protoagent_core::profiles::claude_hooks;

    fn claude() -> Profile {
        Profile::builtin("claude").expect("builtin claude profile")
    }

    fn assignment() -> Assignment {
        Assignment {
            args: vec!["--model".into(), "opus".into()],
            prompt: "do it".into(),
            ..Default::default()
        }
    }

    /// The expected command line, wrapped the way this machine's budget mode wraps it.
    fn wrapped(p: &Profile, cmd: &str) -> String {
        wrap_command(cmd, &p.budgets)
    }

    #[test]
    fn the_session_memory_limit_replaces_the_profile_one() {
        let mut p = claude();
        p.budgets.memory_max = Some("8G".into());
        p.budgets.memory_high = Some("6G".into());
        let mut a = assignment();
        let kept = session_budgets(&p, Some(&a));
        assert_eq!(kept.memory_max.as_deref(), Some("8G"));
        assert_eq!(kept.memory_high.as_deref(), Some("6G"));
        a.mem_max = "2G".into();
        let own = session_budgets(&p, Some(&a));
        assert_eq!(own.memory_max.as_deref(), Some("2G"));
        assert_eq!(own.memory_high, None);
    }

    #[test]
    fn resumes_an_existing_session() {
        let p = claude();
        let (sid, cmd) = build_command(&p, "abc", None, None, |s| s == "abc").unwrap();
        assert_eq!(sid, "abc");
        assert_eq!(
            cmd,
            wrapped(&p, &format!("claude --resume 'abc' {}", claude_hooks()))
        );
    }

    #[test]
    fn launches_with_the_given_id_when_not_saved_yet() {
        let p = claude();
        let (sid, cmd) = build_command(&p, "abc", None, None, |_| false).unwrap();
        assert_eq!(sid, "abc");
        assert_eq!(
            cmd,
            wrapped(&p, &format!("claude --session-id 'abc' {}", claude_hooks()))
        );
    }

    #[test]
    fn launches_with_an_assigned_id() {
        let p = claude();
        let (sid, cmd) = build_command(&p, "", None, None, |_| false).unwrap();
        assert!(!sid.is_empty(), "the profile assigns the id");
        assert_eq!(
            cmd,
            wrapped(
                &p,
                &format!("claude --session-id '{sid}' {}", claude_hooks())
            )
        );
    }

    #[test]
    fn prompt_only_on_a_fresh_start() {
        let p = claude();
        let a = assignment();
        let (_, fresh) = build_command(&p, "abc", None, Some(&a), |_| false).unwrap();
        assert_eq!(
            fresh,
            wrapped(
                &p,
                &format!(
                    "claude --session-id 'abc' {} '--model' 'opus' 'do it'",
                    claude_hooks()
                )
            )
        );
        let (_, resumed) = build_command(&p, "abc", None, Some(&a), |_| true).unwrap();
        assert_eq!(
            resumed,
            wrapped(
                &p,
                &format!("claude --resume 'abc' {} '--model' 'opus'", claude_hooks())
            )
        );
        let (sid, forked) = build_command(&p, "", Some("src"), Some(&a), |_| true).unwrap();
        assert_eq!(sid, "");
        assert_eq!(
            forked,
            wrapped(
                &p,
                &format!(
                    "claude --resume 'src' --fork-session {} '--model' 'opus'",
                    claude_hooks()
                )
            )
        );
    }
}
