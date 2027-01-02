//! `Manager` and its public API: create/ensure/fork, stop/restart, persistence.
//! Lifecycle pieces live in `spawn`, `reader` and `watchdog`.

use crate::pty::PtyChild;
use crate::registry::{Registry, Session, Status};
use crate::turn::{Asker, Event};
use protoagent_core::profiles::{load_all, Profile};
use protoagent_core::store::Assignment;
use protoagent_protocol::{NotifyKind, SessionInfo};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

mod reader;
mod spawn;
mod watchdog;

pub(crate) use spawn::sleep_unless_stopped;

/// Control requests `Manager::control` passes to a headless Claude, each checked live.
pub const CONTROL_SUBTYPES: &[&str] = &[
    "interrupt",
    "initialize",
    "set_model",
    "set_permission_mode",
    "get_context_usage",
    "rewind_files",
    "file_suggestions",
    "apply_flag_settings",
    "set_max_thinking_tokens",
    "mcp_status",
    "stop_task",
];

/// How long `Manager::agent_catalog` waits before retrying a failed automatic CLI refresh.
const CATALOG_FAIL_COOLDOWN: Duration = Duration::from_secs(60);

/// How long `Manager::control` waits for the CLI's reply.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

enum RunningHandle {
    Dedicated(Arc<PtyChild>),
    Multiplexed(Arc<crate::channel::SharedPeerControl>),
}

impl RunningHandle {
    fn input_queued_bytes(&self) -> usize {
        match self {
            Self::Dedicated(c) => c.input_queued_bytes(),
            Self::Multiplexed(p) => p.input_queued_bytes(),
        }
    }
}

type ProjectAssignLock = Arc<Mutex<std::collections::HashSet<String>>>;

/// Per-project lock map guarding assignment files and in-flight worktree name reservations,
/// so operations on unrelated repositories never serialize on each other.
#[derive(Clone, Default)]
pub(crate) struct AssignLocks {
    projects: Arc<Mutex<HashMap<PathBuf, ProjectAssignLock>>>,
}

impl AssignLocks {
    pub(crate) fn for_project(&self, workdir: &Path) -> ProjectAssignLock {
        let mut projects = self.projects.lock().unwrap();
        Arc::clone(projects.entry(workdir.to_path_buf()).or_default())
    }
}

/// Checks whether a conversation id is already open outside this daemon (runs a full process scan,
/// so call outside `spawn_lock`).
fn check_external_session(session_id: &str) -> anyhow::Result<()> {
    if session_id.is_empty() {
        return Ok(());
    }
    if let Some(host) = protoagent_core::detect::live_sessions()
        .get(session_id)
        .filter(|h| h.as_str() != "protoagent")
    {
        anyhow::bail!("agent session {session_id} is already open in {host}");
    }
    Ok(())
}

static NEXT_WATCH_SNAPSHOT_ID: AtomicU64 = AtomicU64::new(1);

/// Cached snapshot for `Request::WatchDelta` streams, shared across all delta watchers
/// for a given `Registry::generation()`.
pub struct WatchSnapshot {
    /// Monotonic identity unique to each constructed snapshot (distinct even if two callers
    /// observe the same `gen` while `watch_snapshot_cache` advances).
    pub id: u64,
    pub gen: u64,
    pub sessions: Arc<Vec<SessionInfo>>,
    pub projects_gen: u64,
    pub health_rev: u64,
    pub machine_rev: u64,
    pub github_rev: u64,
    pub linear_rev: u64,
    pub snapshot_bytes: Arc<[u8]>,
}

impl WatchSnapshot {
    pub fn revisions(&self) -> (u64, u64, u64, u64, u64) {
        (
            self.projects_gen,
            self.health_rev,
            self.machine_rev,
            self.github_rev,
            self.linear_rev,
        )
    }
}

/// Computes `(changed, removed)` between two `name`-sorted session slices in O(N + M).
pub fn diff_sessions(
    prev: &[SessionInfo],
    curr: &[SessionInfo],
) -> (Vec<SessionInfo>, Vec<String>) {
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < prev.len() && j < curr.len() {
        match prev[i].name.cmp(&curr[j].name) {
            std::cmp::Ordering::Less => {
                removed.push(prev[i].name.clone());
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                changed.push(curr[j].clone());
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                if prev[i] != curr[j] {
                    changed.push(curr[j].clone());
                }
                i += 1;
                j += 1;
            }
        }
    }
    while i < prev.len() {
        removed.push(prev[i].name.clone());
        i += 1;
    }
    while j < curr.len() {
        changed.push(curr[j].clone());
        j += 1;
    }
    (changed, removed)
}

pub struct Manager {
    pub reg: Registry,
    pub daemon_pid: i32,
    pub shutdown: Arc<std::sync::atomic::AtomicBool>,
    /// check-then-spawn in create/ensure is atomic: two opens (UI+CLI) ≠ two agents.
    spawn_lock: crate::lock_order::Ranked<(), { crate::lock_order::SPAWN }>,
    /// per-project read-modify-write lock of assignment files (`assignments.rs`, `moves.rs`,
    /// discovery, `follow_session_id`); holds names whose worktree is being added outside the lock
    pub(crate) assign_lock: AssignLocks,
    /// incrementally tracked byte totals for in-flight move packages (`moves.rs`)
    pub(crate) move_sizes: Mutex<crate::moves::MoveSizes>,
    /// GitHub poller: this node's token, cache and intervals (`Request::Github`)
    pub github: Mutex<protoagent_core::github::Poller>,
    pub linear: Mutex<protoagent_core::linear::Poller>,
    /// queue of the pipeline engine thread (`pipelines.rs`)
    pub(crate) engine: crate::pipelines::Queue,
    /// live autonomous intake telemetry written by `trigger-loop` and read by `IntakeStatus`
    pub(crate) intake_telemetry: crate::triggers::IntakeTelemetry,
    /// leaf mutex serializing `IntakeAction` writes to `.protoagent/PAUSE` and `queue.json`
    pub(crate) intake_lock: Mutex<()>,
    /// per-session `ctl.sock` listeners (`server/ctl.rs`)
    pub(crate) ctl: crate::server::CtlHub,
    /// per-session content-addressed blob store (`blobs.rs`)
    pub blobs: Arc<crate::blobs::BlobStore>,
    /// isolated `"blob-io"` thread and `"fs-callbacks"` worker pool (`fs_workers.rs`)
    pub fs_workers: Arc<crate::fs_workers::FsWorkers>,
    /// pool of shared ACP/RPC servers keyed by `MultiplexKey` (`channel.rs`)
    pub shared_servers: Arc<crate::channel::SharedServerPool>,
    /// the serialized `SessionsUpdate` of a `changes` generation, shared by all watch clients
    watch_cache: Mutex<Option<(u64, Arc<[u8]>)>>,
    /// generation-cached snapshot for `Request::WatchDelta` clients
    watch_snapshot_cache: Mutex<Option<Arc<WatchSnapshot>>>,
    /// session summaries asked for by `Request::Project { summarize }`
    pub summarizer: crate::summarizer::Summarizer,
    /// serializes CLI model-catalog refreshes and tracks recent failures for cooldown
    catalog_refresh: Mutex<HashMap<protoagent_protocol::AgentKind, Instant>>,
    /// cached CLI binary probes for `Request::NodeConfig`
    node_clients_cache: Mutex<
        Option<(
            Instant,
            Vec<protoagent_core::project_config::ClientBinaryProbe>,
        )>,
    >,
    /// registration id in the process-wide reaper registry (0 = not registered)
    reaper_id: AtomicU64,
}

impl Drop for Manager {
    fn drop(&mut self) {
        // Stop and reap shared multiplexed servers while the reaper registration is still live.
        self.shared_servers.shutdown_and_join();
        let id = self.reaper_id.swap(0, Ordering::Relaxed);
        if id != 0 {
            watchdog::deregister_reaper(id);
        }
    }
}

impl Manager {
    pub fn new(home: PathBuf, daemon_pid: i32) -> Self {
        let reg = Registry::new(home);
        std::fs::create_dir_all(&reg.logs_dir).ok();
        let blobs = Arc::new(crate::blobs::BlobStore::new(reg.logs_dir.clone()));
        let sessions_for_gc = Arc::clone(&reg.sessions);
        let active_sessions_fn: Arc<dyn Fn() -> std::collections::HashSet<String> + Send + Sync> =
            Arc::new(move || {
                let sessions: Vec<_> = sessions_for_gc.read().unwrap().values().cloned().collect();
                sessions
                    .into_iter()
                    .filter(|s| s.status() == Status::Running)
                    .map(|s| s.name.clone())
                    .collect()
            });
        let fs_workers = Arc::new(
            crate::fs_workers::FsWorkers::spawn(Arc::clone(&blobs), active_sessions_fn)
                .expect("spawn blob-io and fs-callbacks worker threads"),
        );
        let shared_servers = Arc::new(crate::channel::SharedServerPool::new(reg.clone()));
        Self {
            shutdown: Arc::clone(&reg.shutdown),
            reg,
            daemon_pid,
            spawn_lock: crate::lock_order::Ranked::new(()),
            assign_lock: AssignLocks::default(),
            move_sizes: Mutex::default(),
            github: Mutex::default(),
            linear: Mutex::default(),
            engine: Default::default(),
            intake_telemetry: Default::default(),
            intake_lock: Mutex::default(),
            ctl: Default::default(),
            blobs,
            fs_workers,
            shared_servers,
            watch_cache: Mutex::default(),
            watch_snapshot_cache: Mutex::default(),
            summarizer: Default::default(),
            catalog_refresh: Mutex::default(),
            node_clients_cache: Mutex::default(),
            reaper_id: AtomicU64::new(0),
        }
    }

    /// Returns node-local per-agent model and custom-agent catalogs, refreshing stale (or
    /// explicitly requested) CLI caches under a single-flight mutex with failure cooldown.
    pub fn agent_catalog(
        &self,
        workdir: Option<&str>,
        refresh: bool,
    ) -> Vec<protoagent_protocol::AgentCatalog> {
        let home = &self.reg.home;
        let wd = workdir.map(Path::new);
        let needs_refresh = refresh
            || protoagent_core::backend::all_backends()
                .iter()
                .any(|b| b.catalog_stale(home));
        if needs_refresh {
            let mut failed = self.catalog_refresh.lock().unwrap();
            for backend in protoagent_core::backend::all_backends() {
                let stale = backend.catalog_stale(home);
                if !refresh && !stale {
                    continue;
                }
                if !refresh
                    && failed
                        .get(&backend.kind())
                        .is_some_and(|at| at.elapsed() < CATALOG_FAIL_COOLDOWN)
                {
                    continue;
                }
                match backend.refresh_catalog(home) {
                    Ok(()) => {
                        failed.remove(&backend.kind());
                    }
                    Err(e) => {
                        dwarn!("daemon", "catalog refresh {:?}: {e:#}", backend.kind());
                        failed.insert(backend.kind(), Instant::now());
                    }
                }
            }
        }
        protoagent_core::backend::agent_catalogs(home, wd)
    }

    /// Returns installed CLI agent binaries and user-level (`~`) agent configs on this node.
    /// Binary probes are cached for 60 s unless `refresh` is true.
    pub fn node_config(&self, refresh: bool) -> protoagent_core::project_config::NodeAgentConfig {
        const PROBE_TTL: Duration = Duration::from_secs(60);
        let probes = {
            let guard = self.node_clients_cache.lock().unwrap();
            if !refresh {
                if let Some((at, cached)) = guard.as_ref() {
                    if at.elapsed() < PROBE_TTL {
                        Some(cached.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };
        let probes = match probes {
            Some(p) => p,
            None => {
                let fresh = protoagent_core::project_config::probe_installed_clients();
                *self.node_clients_cache.lock().unwrap() = Some((Instant::now(), fresh.clone()));
                fresh
            }
        };
        let user_home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                self.reg
                    .home
                    .parent()
                    .unwrap_or(&self.reg.home)
                    .to_path_buf()
            });
        protoagent_core::project_config::scan_node_config(&user_home, &probes)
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
            dwarn!("daemon", "profile warning: {w}");
        }
        profiles
            .into_iter()
            .find(|p| p.name == profile_name)
            .ok_or_else(|| anyhow::anyhow!("profile \"{profile_name}\" not found"))
    }

    /// Loads sessions.json (v1 format): all running → stopped.
    /// Returns the names of sessions that were running (resume-on-start candidates).
    pub fn load_persisted(&self) -> Vec<String> {
        let path = protoagent_core::paths::sessions_file(&self.reg.home);
        let Some(infos) = protoagent_core::paths::read_json_or_set_aside::<Vec<SessionInfo>>(&path)
        else {
            return Vec::new();
        };
        let recoveries: std::collections::BTreeMap<
            String,
            protoagent_core::acp::TurnRecoveryState,
        > = std::fs::read(self.reg.home.join("turn_recovery.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut was_running = Vec::new();
        let mut profiles_cache: std::collections::HashMap<String, Vec<Profile>> =
            std::collections::HashMap::new();
        let mut sessions = Vec::with_capacity(infos.len());
        let logs = self.reg.logs_dir.clone();
        for mut info in infos {
            if info.status == Status::Running {
                was_running.push(info.assignment_id.clone().unwrap_or(info.name.clone()));
                info.status = Status::Stopped;
                info.exit_code = protoagent_protocol::EXIT_UNKNOWN;
                info.pid = 0;
            }
            let assignment_id = info
                .assignment_id
                .clone()
                .unwrap_or_else(|| info.name.clone());
            let assignment = (!info.workdir.is_empty())
                .then(|| {
                    protoagent_core::store::read_assignment(
                        std::path::Path::new(&info.workdir),
                        &assignment_id,
                    )
                })
                .flatten();
            let headless = assignment.as_ref().is_some_and(|a| a.headless);
            let profile = info
                .profile
                .clone()
                .filter(|p| !p.is_empty())
                .or_else(|| assignment.as_ref().map(|a| a.agent.clone()))
                .unwrap_or_default();
            let loaded_profile = if !profile.is_empty() && !info.workdir.is_empty() {
                let profiles = profiles_cache
                    .entry(info.workdir.clone())
                    .or_insert_with(|| {
                        let pd = PathBuf::from(&info.workdir);
                        let (p, warnings) = load_all(&self.reg.home, Some(&pd));
                        for w in warnings {
                            dwarn!("daemon", "profile warning: {w}");
                        }
                        p
                    });
                profiles.iter().find(|p| p.name == profile)
            } else {
                None
            };
            let kind = loaded_profile
                .map(protoagent_core::agent::for_profile)
                .unwrap_or_else(|| {
                    info.agent_kind
                        .unwrap_or_else(|| protoagent_core::agent::AgentKind::from_name(&profile))
                });
            info.agent_kind = Some(kind);
            let detect_dir = loaded_profile
                .map(|p| p.detect.dir.clone())
                .unwrap_or_default();
            let detect_db = loaded_profile
                .map(|p| p.detect.db.clone())
                .unwrap_or_default();
            let cmd = info.cmd.clone();
            let rec = recoveries.get(&assignment_id).cloned().unwrap_or_default();
            let session = Session {
                headless,
                kind,
                detect_dir,
                detect_db,
                turn_recovery: crate::lock_order::Ranked::new(rec),
                ..Session::new(&assignment_id, &profile, &cmd, info, None, &logs)
            };
            // a stopped session shows its last screen, rebuilt from the log tail when first
            // asked for: parsing every log here delayed the bind (headless replays NDJSON/feed)
            session.screen_pending.store(!headless, Ordering::Relaxed);
            sessions.push(Arc::new(session));
        }
        let mut reg = self.reg.sessions.write().unwrap();
        for session in sessions {
            reg.insert(session.name.clone(), session);
        }
        was_running
    }

    /// resume-on-start (PLAN 4.5.5): sessions that were running when the daemon crashed
    /// or stopped are restarted with the same session id. Policy —
    /// `PROTOAGENT_RESUME_ON_START=manual` disables it.
    pub fn resume_on_start(&self, names: &[String]) {
        if std::env::var("PROTOAGENT_RESUME_ON_START").as_deref() == Ok("manual") {
            return;
        }
        let mut resumed = false;
        for name in names {
            let Ok(s) = self.reg.get(name) else { continue };
            let info = s.snapshot();
            // assignment is the source of truth: deleted → do not resume; take the id from
            // there if the daemon did not know it (sessions.json from older versions)
            let workdir = std::path::Path::new(&info.workdir);
            let Some(a) = protoagent_core::store::read_assignment(workdir, name) else {
                dwarn!("daemon", "resume {name}: assignment file gone, skipped");
                continue;
            };
            if !a.run.is_empty() {
                continue; // a pipeline step: the engine brings it back
            }
            let sid = Some(info.agent_session_id)
                .filter(|x| !x.is_empty())
                .unwrap_or(a.agent_session_id);
            let profile = info.profile.clone().unwrap_or(a.agent);
            match self.ensure_inner(
                name,
                &profile,
                &info.workdir,
                Some(sid),
                BTreeMap::new(),
                false,
            ) {
                Ok(_) => {
                    resumed = true;
                    dinfo!("daemon", "resumed {name} ({profile})");
                }
                Err(e) => dwarn!("daemon", "resume {name}: {e:#}"),
            }
        }
        // Batch the synchronous snapshot once after resuming all sessions (avoids O(N²) fsyncs).
        if resumed && !self.reg.shutdown.load(Ordering::SeqCst) {
            self.reg.persist_now();
        }
    }

    pub fn persist(&self) {
        self.reg.persist();
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        let reg = self.reg.sessions.read().unwrap();
        let mut v: Vec<SessionInfo> = reg.values().map(|s| s.snapshot()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// The serialized `SessionsUpdate` as of generation `gen` (read before calling): built once
    /// per generation however many clients watch. Never overwrites a newer cached generation
    /// with an older `gen`.
    pub fn watch_update(&self, gen: u64) -> Arc<[u8]> {
        let mut cache = self.watch_cache.lock().unwrap();
        if let Some((g, bytes)) = &*cache {
            if *g >= gen {
                return Arc::clone(bytes);
            }
        }
        let update = protoagent_protocol::SessionsUpdate {
            sessions: self.list(),
            projects_gen: Some(self.reg.projects_gen()),
        };
        let bytes: Arc<[u8]> = serde_json::to_vec(&update).unwrap_or_default().into();
        if cache.as_ref().is_none_or(|(g, _)| gen > *g) {
            *cache = Some((gen, Arc::clone(&bytes)));
        }
        bytes
    }

    /// Generation-cached snapshot and revision counters for `Request::WatchDelta` clients.
    /// Never overwrites a newer cached generation with an older `gen`.
    pub fn watch_snapshot(&self, gen: u64) -> Arc<WatchSnapshot> {
        #[derive(serde::Serialize)]
        struct SnapshotRef<'a> {
            #[serde(rename = "type")]
            kind: &'static str,
            sessions: &'a [SessionInfo],
            projects_gen: u64,
            health_rev: u64,
            machine_rev: u64,
            github_rev: u64,
            linear_rev: u64,
        }

        let mut cache = self.watch_snapshot_cache.lock().unwrap();
        if let Some(snap) = &*cache {
            if snap.gen >= gen {
                return Arc::clone(snap);
            }
        }
        let sessions = Arc::new(self.list());
        let projects_gen = self.reg.projects_gen();
        let health_rev = self.reg.health_rev();
        let machine_rev = self.reg.machine_rev();
        let github_rev = self.reg.github_rev();
        let linear_rev = self.reg.linear_rev();
        let frame = SnapshotRef {
            kind: "snapshot",
            sessions: &sessions,
            projects_gen,
            health_rev,
            machine_rev,
            github_rev,
            linear_rev,
        };
        let snapshot_bytes: Arc<[u8]> = serde_json::to_vec(&frame).unwrap_or_default().into();
        let snap = Arc::new(WatchSnapshot {
            id: NEXT_WATCH_SNAPSHOT_ID.fetch_add(1, Ordering::Relaxed),
            gen,
            sessions,
            projects_gen,
            health_rev,
            machine_rev,
            github_rev,
            linear_rev,
            snapshot_bytes,
        });
        if cache.as_ref().is_none_or(|c| gen > c.gen) {
            *cache = Some(Arc::clone(&snap));
        }
        snap
    }

    pub fn create(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        session_id: Option<String>,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        // Full OS process scan runs outside `spawn_lock`.
        if let Some(sid) = session_id.as_deref() {
            check_external_session(sid)?;
        }
        let info = {
            let _guard = self.spawn_lock.lock().unwrap();
            self.create_locked(name, profile_name, workdir, session_id, env)?
        };
        if !self.reg.shutdown.load(Ordering::SeqCst) {
            self.reg.persist_now();
        }
        Ok(info)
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
        // the id is assigned by the profile (claude --session-id) or the client finds it
        // via discovery after launch; the response includes agent_session_id if known.
        let sid = session_id.unwrap_or_default();
        self.spawn_session(name, &profile, workdir, &sid, env, None)
    }

    /// Idempotent launch: running → ok; stopped → restart without losing the log.
    pub fn ensure(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        session_id: Option<String>,
        env: BTreeMap<String, String>,
    ) -> anyhow::Result<SessionInfo> {
        self.ensure_inner(name, profile_name, workdir, session_id, env, true)
    }

    fn ensure_inner(
        &self,
        name: &str,
        profile_name: &str,
        workdir: &str,
        session_id: Option<String>,
        env: BTreeMap<String, String>,
        persist: bool,
    ) -> anyhow::Result<SessionInfo> {
        // Fast path without taking `spawn_lock` or scanning processes; re-checked under lock.
        let existing_sid = match self.reg.get(name) {
            Ok(s) => {
                if s.status() == Status::Running {
                    return Ok(s.snapshot());
                }
                match session_id.as_deref() {
                    Some(x) if !x.is_empty() => x.to_string(),
                    _ => s.snapshot().agent_session_id,
                }
            }
            Err(_) => session_id.clone().unwrap_or_default(),
        };
        check_external_session(&existing_sid)?;
        let (info, spawned) = {
            let _guard = self.spawn_lock.lock().unwrap();
            match self.reg.get(name) {
                Ok(s) => {
                    if s.status() == Status::Running {
                        (s.snapshot(), false)
                    } else {
                        let profile = self.resolve_profile(workdir, profile_name)?;
                        let sid = match session_id {
                            Some(x) if !x.is_empty() => x,
                            _ => s.snapshot().agent_session_id,
                        };
                        (
                            self.spawn_session(name, &profile, workdir, &sid, env, None)?,
                            true,
                        )
                    }
                }
                Err(_) => (
                    self.create_locked(name, profile_name, workdir, session_id, env)?,
                    true,
                ),
            }
        };
        // Synchronous persist runs outside `spawn_lock` so concurrent spawns don't wait on fsync.
        if spawned && persist && !self.reg.shutdown.load(Ordering::SeqCst) {
            self.reg.persist_now();
        }
        Ok(info)
    }

    /// Forks conversation `from` into a new session `name` (if it already exists, plain ensure:
    /// after the first run the fork has its own id, found by discovery).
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
        let info = {
            let _guard = self.spawn_lock.lock().unwrap();
            let profile = self.resolve_profile(workdir, profile_name)?;
            self.spawn_session(name, &profile, workdir, "", env, Some(from))?
        };
        if !self.reg.shutdown.load(Ordering::SeqCst) {
            self.reg.persist_now();
        }
        Ok(info)
    }

    /// Updates the idle shutdown TTL for shared multiplexed ACP/RPC servers.
    pub fn set_shared_server_idle_ttl(&self, ttl: Duration) {
        self.shared_servers.set_idle_ttl(ttl);
    }

    /// Number of currently live or warm-idle shared multiplexed server processes.
    pub fn shared_server_count(&self) -> usize {
        self.shared_servers.server_count()
    }

    /// The session and its live dedicated child process, or an error if not running on a pipe/PTY.
    fn running_child(&self, name: &str) -> anyhow::Result<(Arc<Session>, Arc<PtyChild>)> {
        let s = self.reg.get(name)?;
        let child = s.child.lock().unwrap().clone();
        let child = child.ok_or_else(|| anyhow::anyhow!("session \"{name}\" is not running"))?;
        Ok((s, child))
    }

    /// The session and its live transport handle (dedicated child or multiplexed peer).
    fn running_handle(&self, name: &str) -> anyhow::Result<(Arc<Session>, RunningHandle)> {
        let s = self.reg.get(name)?;
        let child = s.child.lock().unwrap().clone();
        if let Some(c) = child {
            return Ok((s, RunningHandle::Dedicated(c)));
        }
        let peer = s.peer_control.lock().unwrap().clone();
        if let Some(p) = peer {
            return Ok((s, RunningHandle::Multiplexed(p)));
        }
        anyhow::bail!("session \"{name}\" is not running")
    }

    pub fn stop(&self, name: &str) -> anyhow::Result<()> {
        let (s, handle) = self.running_handle(name)?;
        s.user_stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(mb) = &s.driver_mailbox {
            mb.request_shutdown();
        }
        self.ctl.close(name);
        match handle {
            RunningHandle::Multiplexed(peer) => {
                // Never close stdin or signal the shared server when stopping one logical session.
                if !peer.wait_done(Duration::from_secs(5)) {
                    peer.detach();
                    peer.wait_done(Duration::from_secs(1));
                }
                Ok(())
            }
            RunningHandle::Dedicated(child) => {
                // a headless agent exits on end of input after flushing its transcript; SIGTERM only
                // if it does not
                if child.close_input() && child.wait_done(Duration::from_secs(5)) {
                    return Ok(());
                }
                child.terminate();
                if !child.wait_done(Duration::from_secs(5)) {
                    child.kill();
                    child.wait_done(Duration::from_secs(3));
                }
                Ok(())
            }
        }
    }

    /// An error while all work is halted (`halt`).
    pub(crate) fn refuse_if_halted(&self) -> anyhow::Result<()> {
        if protoagent_core::paths::halted_file(&self.reg.home).exists() {
            anyhow::bail!("all work is halted: resume it to start sessions");
        }
        Ok(())
    }

    /// Stops all currently running sessions with batched single-pass `/proc` scans for SIGTERM
    /// and SIGKILL (avoiding N concurrent `/proc` walks and N-thread fan-out on halt/shutdown).
    pub fn stop_all_running(&self) {
        let sessions: Vec<Arc<Session>> = self
            .reg
            .sessions
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect();
        let mut children: Vec<Arc<PtyChild>> = Vec::new();
        let mut peers: Vec<Arc<crate::channel::SharedPeerControl>> = Vec::new();
        for s in sessions {
            if s.status() != Status::Running {
                continue;
            }
            s.user_stopped
                .store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(mb) = &s.driver_mailbox {
                mb.request_shutdown();
            }
            let child = s.child.lock().unwrap().clone();
            if let Some(c) = child {
                children.push(c);
            } else if let Some(p) = s.peer_control.lock().unwrap().clone() {
                peers.push(p);
            }
        }
        if !peers.is_empty() {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            for p in &peers {
                if !p.wait_done(deadline.saturating_duration_since(std::time::Instant::now())) {
                    p.detach();
                    p.wait_done(Duration::from_secs(1));
                }
            }
        }
        let stop_shared = self.reg.shutdown.load(Ordering::SeqCst)
            || protoagent_core::paths::halted_file(&self.reg.home).exists();
        if children.is_empty() {
            if stop_shared {
                self.shared_servers.stop_all_servers();
            }
            return;
        }

        // Phase 1: close pipe stdin on headless sessions so they flush and exit gracefully.
        let mut closed_pipe = Vec::new();
        for child in &children {
            if child.close_input() {
                closed_pipe.push(Arc::clone(child));
            }
        }
        if !closed_pipe.is_empty() {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            for child in &closed_pipe {
                child.wait_done(deadline.saturating_duration_since(std::time::Instant::now()));
            }
        }

        // Phase 2: single /proc pass + SIGTERM for everything still alive.
        children.retain(|c| !c.is_done());
        if !children.is_empty() {
            let pids: Vec<i32> = children.iter().map(|c| c.pid).collect();
            let members = protoagent_sys::session_members_map(&pids);
            for child in &children {
                let m = members.get(&child.pid).map_or(&[][..], Vec::as_slice);
                child.terminate_with_members(m);
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            for child in &children {
                child.wait_done(deadline.saturating_duration_since(std::time::Instant::now()));
            }

            // Phase 3: single /proc pass + SIGKILL for survivors.
            children.retain(|c| !c.is_done());
            if !children.is_empty() {
                let pids: Vec<i32> = children.iter().map(|c| c.pid).collect();
                let members = protoagent_sys::session_members_map(&pids);
                for child in &children {
                    let m = members.get(&child.pid).map_or(&[][..], Vec::as_slice);
                    child.kill_with_members(m);
                }
                let deadline = std::time::Instant::now() + Duration::from_secs(3);
                for child in &children {
                    child.wait_done(deadline.saturating_duration_since(std::time::Instant::now()));
                }
            }
        }
        if stop_shared {
            self.shared_servers.stop_all_servers();
        }
    }

    /// Halt on: no session starts until it is off (the `halted` file, so it outlives the
    /// daemon) and every running one is stopped, all at once. Off: sessions start again.
    pub fn halt(&self, on: bool) -> anyhow::Result<()> {
        let path = protoagent_core::paths::halted_file(&self.reg.home);
        {
            let _guard = self.spawn_lock.lock().unwrap();
            match on {
                true => std::fs::write(&path, b"")?,
                false => match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                },
            }
        }
        if on {
            self.stop_all_running();
        }
        self.reg.health_changed();
        self.reg.projects_changed();
        Ok(())
    }

    /// The user's Stop: a running session is stopped; a failed one, whose process is already
    /// gone, is marked stopped so it no longer shows as an error.
    pub fn user_stop(&self, name: &str) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        if s.status() == Status::Failed && s.live_pid().is_none() {
            let code = s.snapshot().exit_code;
            s.set_status(Status::Stopped, code);
            self.persist();
            self.reg.notify();
            return Ok(());
        }
        self.stop(name)
    }

    /// The user's colour tag for the session; it outlives restarts (`sessions.json`).
    pub fn set_color(&self, name: &str, color: Option<u8>) -> anyhow::Result<()> {
        self.reg.get(name)?.info.lock().unwrap().color = color;
        self.persist();
        self.reg.notify();
        Ok(())
    }

    pub fn delete(&self, name: &str) -> anyhow::Result<()> {
        if let Ok(s) = self.reg.get(name) {
            if s.status() == Status::Running {
                let _ = self.stop(name);
            }
        }
        self.ctl.close(name);
        for p in protoagent_core::paths::session_logs(&self.reg.logs_dir, name) {
            let _ = std::fs::remove_file(p);
        }
        self.blobs.delete_session(name);
        let removed = self.reg.sessions.write().unwrap().remove(name);
        let was_removed = removed.is_some();
        if let Some(s) = removed {
            if let Some(pid) = s.child.lock().unwrap().as_ref().map(|c| c.pid) {
                self.reg.unregister_pid(pid, &s);
            }
        }
        self.persist();
        if was_removed {
            self.reg.notify();
        }
        Ok(())
    }

    /// Names of sessions currently in [`Status::Running`] (pinned against blob GC).
    pub fn active_session_names(&self) -> std::collections::HashSet<String> {
        let sessions: Vec<_> = self
            .reg
            .sessions
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect();
        sessions
            .into_iter()
            .filter(|s| s.status() == Status::Running)
            .map(|s| s.name.clone())
            .collect()
    }

    /// Persists a base64-encoded blob (`<= 2 MiB` raw) and enforces the global blob cap
    /// against stopped sessions.
    pub fn blob_put(
        &self,
        session: &str,
        mime: &str,
        data_b64: &str,
    ) -> anyhow::Result<protoagent_protocol::BlobRef> {
        let r = self.blobs.put_b64(session, mime, data_b64)?;
        let active = self.active_session_names();
        let _ = self.blobs.gc(&active);
        Ok(r)
    }

    /// Reads a bounded slice (`limit <= 1 MiB`) from a session's content-addressed blob store.
    pub fn blob_get(
        &self,
        session: &str,
        sha256: &str,
        offset: u64,
        limit: u32,
    ) -> anyhow::Result<crate::blobs::BlobSlice> {
        Ok(self.blobs.get(session, sha256, offset, limit)?)
    }

    /// Requests live redacted [`WireRing`](crate::driver_runtime::WireRing) flush to
    /// `{name}.wire.jsonl` for one session (or all running sessions when `name` is `None`),
    /// waiting briefly on `rpc-io` for the off-shard `"blob-io"` write to finish so
    /// `protoagent doctor` sees up-to-date dumps immediately. Non-running sessions already flushed
    /// on exit and are skipped without waiting for a dead mailbox timeout.
    pub fn flush_wire_rings(&self, name: Option<&str>) -> anyhow::Result<()> {
        let targets: Vec<Arc<Session>> = if let Some(target) = name {
            let s = self.reg.get(target)?;
            vec![s]
        } else {
            self.reg
                .sessions
                .read()
                .unwrap()
                .values()
                .filter(|s| s.status() == Status::Running)
                .cloned()
                .collect()
        };
        let mut rxs = Vec::new();
        for s in targets {
            if s.info.lock().unwrap().status != Status::Running {
                continue;
            }
            if let Some(mb) = &s.driver_mailbox {
                let (tx, rx) = crossbeam_channel::bounded(1);
                mb.request_wire_flush_ack(tx);
                rxs.push((s.name.clone(), rx));
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        for (sname, rx) in rxs {
            let remain = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remain) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => dwarn!("daemon", "{sname}: live wire ring flush failed: {e}"),
                Err(_) => dwarn!("daemon", "{sname}: live wire ring flush timed out"),
            }
        }
        Ok(())
    }

    /// Flushes every session's `RotatingLog` `BufWriter` without holding `sessions.read()`.
    pub fn flush_all_logs(&self) {
        let sessions: Vec<Arc<Session>> = self
            .reg
            .sessions
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect();
        for s in sessions {
            s.log.lock().unwrap().flush();
        }
    }

    /// Graceful daemon shutdown (used by the `SIGTERM`/`SIGINT` handler and tests):
    /// 1. latches `shutdown` so background `registry-persist` cannot overwrite the snapshot,
    /// 2. synchronously flushes `sessions.json` (keeping running sessions for resume-on-start)
    ///    and any debounced `turn_recovery.json` via `atomic_write_durable`,
    /// 3. flushes live driver `WireRing`s before stopping processes,
    /// 4. stops all running sessions,
    /// 5. flushes every session's `RotatingLog` `BufWriter`,
    /// 6. drains queued `"blob-io"` wire-ring / spill writes,
    /// 7. closes `ctl.sock` listeners and removes the daemon socket file.
    pub fn shutdown_gracefully(&self, sock: Option<&Path>) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.reg.persist_now();
        let _ = self.flush_wire_rings(None);
        self.stop_all_running();
        self.flush_all_logs();
        if !self
            .fs_workers
            .blob_io
            .flush_pending(Duration::from_secs(2))
        {
            dwarn!("daemon", "shutdown: timed out draining blob-io worker");
        }
        self.ctl.close_all();
        if let Some(sock) = sock {
            let _ = std::fs::remove_file(sock);
        }
    }

    pub fn session_write(&self, name: &str, data: &[u8]) -> anyhow::Result<()> {
        let (s, handle) = self.running_handle(name)?;
        if s.headless && s.driver_mailbox.is_some() {
            let raw = std::str::from_utf8(data).unwrap_or_default().trim();
            let text = if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
                match v.get("message").and_then(|m| m.get("content")) {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(serde_json::Value::Array(blocks)) => {
                        let mut parts = Vec::new();
                        for b in blocks {
                            match b.get("type").and_then(serde_json::Value::as_str) {
                                Some("text") => {
                                    if let Some(t) =
                                        b.get("text").and_then(serde_json::Value::as_str)
                                    {
                                        parts.push(t.to_string());
                                    }
                                }
                                Some("image") => {
                                    anyhow::bail!(
                                        "inline image blocks are not accepted on session_write for ACP/RPC sessions; use session_prompt with blob_put"
                                    );
                                }
                                _ => {}
                            }
                        }
                        parts.join("\n")
                    }
                    _ => v
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| raw.to_string()),
                }
            } else {
                raw.to_string()
            };
            if text.is_empty() {
                return Ok(());
            }
            return self.session_prompt(name, text, Vec::new());
        }
        let RunningHandle::Dedicated(child) = handle else {
            anyhow::bail!("session \"{name}\" is multiplexed without a driver mailbox");
        };
        let room = child.reserve_input(data.len())?;
        let turn_changed = s.user_input(data);
        room.send(data)?;
        s.queue_echo(data);
        if turn_changed {
            self.reg.notify();
        }
        Ok(())
    }

    /// Sends a structured prompt to a driver-backed headless session via its [`DriverMailbox`].
    pub fn session_prompt(
        &self,
        name: &str,
        text: String,
        images: Vec<protoagent_protocol::BlobRef>,
    ) -> anyhow::Result<()> {
        let (s, handle) = self.running_handle(name)?;
        anyhow::ensure!(s.headless, "session \"{name}\" is not headless");
        if let Some(mb) = &s.driver_mailbox {
            let escaped_text_len = serde_json::to_string(&text)
                .map(|s| s.len())
                .unwrap_or_else(|_| text.len().saturating_mul(6));
            let est_bytes = escaped_text_len
                .saturating_add(512)
                .saturating_add(images.len().saturating_mul(256));
            let queued = handle.input_queued_bytes();
            if queued.saturating_add(est_bytes) > crate::channel::STDIN_USER_SOFT_LIMIT {
                return Err(anyhow::Error::new(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "the agent is not reading its input",
                )));
            }
            mb.push_command(protoagent_core::driver::DriverCommand::Prompt { text, images })
                .map_err(anyhow::Error::new)
        } else if images.is_empty() {
            let RunningHandle::Dedicated(child) = handle else {
                anyhow::bail!("session \"{name}\" is multiplexed without a driver mailbox");
            };
            let line = s.kind.headless_user_message(&text);
            let bytes = line.as_bytes();
            let room = child.reserve_input(bytes.len())?;
            let turn_changed = s.user_input(bytes);
            room.send(bytes)?;
            s.queue_echo(bytes);
            if turn_changed {
                self.reg.notify();
            }
            Ok(())
        } else {
            anyhow::bail!("session \"{name}\" does not use an ACP/RPC driver for image blobs");
        }
    }

    /// Writes a semantic [`protoagent_protocol::PermissionDecision`] to a headless agent's
    /// stdin by translating it through the session's driver mailbox or `HeadlessProtocol` backend.
    pub fn session_permission(
        &self,
        name: &str,
        request_id: &str,
        decision: protoagent_protocol::PermissionDecision,
    ) -> anyhow::Result<()> {
        let (s, handle) = self.running_handle(name)?;
        anyhow::ensure!(s.headless, "session \"{name}\" is not headless");
        if let Some(mb) = &s.driver_mailbox {
            mb.push_command(protoagent_core::driver::DriverCommand::Permission {
                request_id: request_id.to_string(),
                decision,
            })
            .map_err(anyhow::Error::new)?;
            if s.on_turn(Event::Input) {
                self.reg.notify();
            }
            return Ok(());
        }
        let RunningHandle::Dedicated(child) = handle else {
            anyhow::bail!("session \"{name}\" is multiplexed without a driver mailbox");
        };
        let response = protoagent_core::backend::backend(s.kind)
            .headless()
            .and_then(|hp| hp.encode_permission(&decision))
            .ok_or_else(|| anyhow::anyhow!("agent of \"{name}\" takes no permission replies"))?;
        self.send_permission_reply(&s, &child, name, request_id, response)
    }

    /// Sends a semantic [`protoagent_protocol::SessionControl`] command to a headless agent by
    /// translating it through the session's driver mailbox or `HeadlessProtocol` backend.
    pub fn session_control(
        &self,
        name: &str,
        control: protoagent_protocol::SessionControl,
    ) -> anyhow::Result<serde_json::Value> {
        let (s, handle) = self.running_handle(name)?;
        anyhow::ensure!(s.headless, "session \"{name}\" is not headless");
        if let Some(mb) = &s.driver_mailbox {
            mb.push_command(protoagent_core::driver::DriverCommand::Control { control })
                .map_err(anyhow::Error::new)?;
            return Ok(serde_json::json!({"queued": true}));
        }
        let RunningHandle::Dedicated(child) = handle else {
            anyhow::bail!("session \"{name}\" is multiplexed without a driver mailbox");
        };
        anyhow::ensure!(
            s.kind.caps().control_requests,
            "agent of \"{name}\" takes no control requests"
        );
        let request = protoagent_core::backend::backend(s.kind)
            .headless()
            .and_then(|hp| hp.encode_control(&control))
            .ok_or_else(|| anyhow::anyhow!("agent of \"{name}\" takes no control requests"))?;
        Self::send_control_request(&s, &child, name, control.label(), &request)
    }

    /// Writes the answer to a pending `can_use_tool` question to the agent's stdin, once. A
    /// question already answered or cancelled is refused: the CLI expects no second reply.
    pub fn answer_permission(
        &self,
        name: &str,
        request_id: &str,
        response: serde_json::Value,
    ) -> anyhow::Result<()> {
        serde_json::from_value::<protoagent_core::feed::Answer>(response.clone())
            .map_err(|e| anyhow::anyhow!("not a permission answer: {e}"))?;
        let (s, child) = self.running_child(name)?;
        self.send_permission_reply(&s, &child, name, request_id, response)
    }

    /// Sends a control request (`{"subtype": …, …}`) to a headless agent and returns the
    /// `response` of its `control_response`. Only `CONTROL_SUBTYPES` pass: each form is
    /// checked against the real CLI before it is added there.
    pub fn control(
        &self,
        name: &str,
        request: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let subtype = request["subtype"].as_str().unwrap_or_default();
        anyhow::ensure!(
            CONTROL_SUBTYPES.contains(&subtype),
            "control request {subtype:?} is not supported"
        );
        let (s, child) = self.running_child(name)?;
        anyhow::ensure!(s.headless, "session \"{name}\" is not headless");
        anyhow::ensure!(
            s.kind.caps().control_requests,
            "agent of \"{name}\" takes no control requests"
        );
        Self::send_control_request(&s, &child, name, subtype, &request)
    }

    fn send_permission_reply(
        &self,
        s: &Session,
        child: &crate::pty::PtyChild,
        name: &str,
        request_id: &str,
        response: serde_json::Value,
    ) -> anyhow::Result<()> {
        let line = serde_json::json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response},
        });
        let line = format!("{line}\n");
        // room first: a refused reply leaves the question open for another try
        let room = child.reserve_input(line.len())?;
        anyhow::ensure!(
            s.asks.lock().unwrap().remove(request_id),
            "no pending question {request_id} in \"{name}\""
        );
        room.send(line.as_bytes())?;
        if s.on_turn(Event::Input) {
            self.reg.notify();
        }
        Ok(())
    }

    fn send_control_request(
        s: &Session,
        child: &crate::pty::PtyChild,
        name: &str,
        subtype: &str,
        request: &serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = format!("pa-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = std::sync::mpsc::channel();
        s.replies.lock().unwrap().insert(id.clone(), tx);
        let line =
            serde_json::json!({"type": "control_request", "request_id": id, "request": request});
        let r = child
            .write(format!("{line}\n").as_bytes())
            .map_err(anyhow::Error::from)
            .and_then(|()| {
                rx.recv_timeout(CONTROL_TIMEOUT)
                    .map_err(|_| anyhow::anyhow!("no reply to {subtype} from \"{name}\""))
            });
        s.replies.lock().unwrap().remove(&id);
        r?.map_err(|e| anyhow::anyhow!("{subtype}: {e}"))
    }

    /// `protoagent notify`: a hook of an older CLI, or a manual report, already sorted by kind.
    pub fn notify(
        &self,
        name: &str,
        kind: NotifyKind,
        message: &str,
        worker: bool,
    ) -> anyhow::Result<()> {
        let asker = if worker {
            Asker::Agent(String::new())
        } else {
            Asker::Main
        };
        self.turn_event(
            name,
            Some(match kind {
                NotifyKind::Wait => Event::Prompt(asker, message.to_string()),
                NotifyKind::Stop => Event::TurnEnd(message.to_string()),
                NotifyKind::Clear => Event::Submit,
            }),
        )
    }

    /// `protoagent hook`: an agent hook's JSON as the agent sent it (Claude Code, Codex, Gemini,
    /// Qwen, Kimi, Cursor, or Vibe; Cline is intentionally skipped).
    pub fn hook(&self, name: &str, raw: &str) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        let Some((sid, ev, source, event_name)) =
            crate::hooks::parse_hook_details(Some(&s.profile_name), raw)
        else {
            ddebug!(
                "hook",
                "{name}: ignored hook payload={}",
                crate::hooks::redact_for_log(raw)
            );
            return Ok(());
        };
        ddebug!(
            "hook",
            "{name}: source={source} event={event_name} sid={} has_ev={}",
            sid.is_some(),
            ev.is_some()
        );
        if let Some(sid) = sid {
            if let Err(e) = self.follow_session_id(name, &sid) {
                dwarn!("hook", "{name}: follow_session_id failed: {e:#}");
            }
        }
        self.turn_event(name, ev)
    }

    /// The agent now writes to conversation `sid` (after `/clear`, a new transcript): the
    /// session and its assignment point there, so the transcript readers and a resume follow.
    fn follow_session_id(&self, name: &str, sid: &str) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        {
            let mut info = s.info.lock().unwrap();
            if info.agent_session_id == sid {
                return Ok(());
            }
            info.agent_session_id = sid.to_string();
        }
        self.reg.persist();
        let workdir = s.workdir.to_string_lossy().to_string();
        let store = protoagent_core::store::Store::open_in(&self.reg.home, &workdir)?;
        let proj_lock = self.assign_lock.for_project(&store.workdir);
        let mut changed = false;
        {
            let _guard = proj_lock.lock().unwrap();
            if let Ok(mut a) = store.get(&s.name) {
                if a.agent_session_id != sid {
                    a.agent_session_id = sid.to_string();
                    store.save(&a)?;
                    changed = true;
                }
            }
        }
        if changed {
            self.reg.projects_changed();
        } else {
            self.reg.notify();
        }
        Ok(())
    }

    fn turn_event(&self, name: &str, ev: Option<Event>) -> anyhow::Result<()> {
        let s = self.reg.get(name)?;
        if ev.is_some_and(|ev| s.on_turn(ev)) {
            self.reg.notify();
        }
        Ok(())
    }

    pub fn session_resize(&self, name: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.running_handle(name)?.0.resize(cols, rows)
    }

    pub fn artifacts(&self, name: &str) -> anyhow::Result<serde_json::Value> {
        let s = self.reg.get(name)?;
        let data = std::fs::read(&s.extracted_path).unwrap_or_else(|_| b"[]".to_vec());
        Ok(serde_json::from_slice(&data).unwrap_or(serde_json::json!([])))
    }

    pub fn signal(&self, name: &str, sig: i32) -> anyhow::Result<()> {
        let (s, handle) = self.running_handle(name)?;
        if s.status() == Status::Running {
            if sig == libc::SIGINT {
                if let Some(mb) = &s.driver_mailbox {
                    mb.push_command(protoagent_core::driver::DriverCommand::Cancel)
                        .map_err(anyhow::Error::new)?;
                    return Ok(());
                }
            }
            match handle {
                RunningHandle::Dedicated(child) => {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(child.pid),
                        nix::sys::signal::Signal::try_from(sig)
                            .unwrap_or(nix::sys::signal::SIGTERM),
                    );
                }
                RunningHandle::Multiplexed(peer) => {
                    // Never signal the shared server PID when targeting a single logical session.
                    if let Some(mb) = &s.driver_mailbox {
                        mb.request_shutdown();
                    } else {
                        peer.detach();
                    }
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_update_is_built_once_per_generation() {
        let home = std::env::temp_dir().join(format!("pa-watch-{}", std::process::id()));
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let gen = m.reg.generation();
        let a = m.watch_update(gen);
        assert!(Arc::ptr_eq(&a, &m.watch_update(gen)));
        m.reg.projects_changed();
        let b = m.watch_update(m.reg.generation());
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(
            String::from_utf8_lossy(&b).contains("\"projects_gen\":1"),
            "{b:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn watch_snapshot_is_built_once_per_generation() {
        let home = std::env::temp_dir().join(format!("pa-watch-snap-{}", std::process::id()));
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let gen = m.reg.generation();
        let a = m.watch_snapshot(gen);
        assert!(Arc::ptr_eq(&a, &m.watch_snapshot(gen)));
        assert_eq!(
            serde_json::from_slice::<protoagent_protocol::WatchDeltaFrame>(&a.snapshot_bytes)
                .expect("snapshot JSON deserializes cleanly"),
            protoagent_protocol::WatchDeltaFrame::Snapshot {
                sessions: (*a.sessions).clone(),
                projects_gen: a.projects_gen,
                health_rev: a.health_rev,
                machine_rev: a.machine_rev,
                github_rev: a.github_rev,
                linear_rev: a.linear_rev,
            }
        );
        m.reg.github_changed();
        let b = m.watch_snapshot(m.reg.generation());
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(b.github_rev > a.github_rev);
        assert_eq!(b.linear_rev, a.linear_rev);
        assert_ne!(a.id, b.id);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn watch_snapshot_does_not_overwrite_cache_backwards_and_assigns_unique_ids() {
        let home = std::env::temp_dir().join(format!("pa-watch-mono-{}", std::process::id()));
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let g0 = m.reg.generation();
        m.reg.github_changed();
        let g1 = m.reg.generation();
        assert!(g1 > g0);

        let newer = m.watch_snapshot(g1);
        let older = m.watch_snapshot(g0);
        assert!(Arc::ptr_eq(&newer, &older));
        assert_eq!(older.gen, g1);

        let u_newer = m.watch_update(g1);
        let u_older = m.watch_update(g0);
        assert!(Arc::ptr_eq(&u_newer, &u_older));

        m.reg.linear_changed();
        let g2 = m.reg.generation();
        let newest = m.watch_snapshot(g2);
        assert!(newest.id > newer.id);
        assert_eq!(newest.gen, g2);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn diff_sessions_detects_added_changed_and_removed() {
        let s = |name: &str, status: Status| SessionInfo {
            name: name.into(),
            status,
            ..Default::default()
        };
        let prev = vec![
            s("a", Status::Running),
            s("b", Status::Running),
            s("c", Status::Stopped),
        ];
        let curr = vec![
            s("a", Status::Running),
            s("b", Status::Stopped),
            s("d", Status::Running),
        ];
        let (changed, removed) = diff_sessions(&prev, &curr);
        assert_eq!(
            changed
                .iter()
                .map(|x| (x.name.as_str(), x.status))
                .collect::<Vec<_>>(),
            vec![("b", Status::Stopped), ("d", Status::Running)]
        );
        assert_eq!(removed, vec!["c"]);
        assert_eq!(diff_sessions(&curr, &curr), (vec![], vec![]));
    }

    /// Headless is for Claude agents (refused before the file exists) and is kept in the file.
    #[test]
    fn headless_assignment_is_claude_only_and_kept() {
        let home = std::env::temp_dir().join(format!("pa-headless-{}", std::process::id()));
        let dir = home.join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let wd = dir.to_str().unwrap();
        let spec = |agent: &str| protoagent_protocol::NewAssignment {
            name: "feed".into(),
            agent: agent.into(),
            headless: true,
            ..Default::default()
        };
        let err = m
            .assignment_new(wd, spec("opencode"), false, None)
            .unwrap_err();
        assert!(
            err.to_string().contains("headless mode is not supported"),
            "{err}"
        );
        let store = protoagent_core::store::Store::open_in(&home, wd).unwrap();
        assert!(store.list().unwrap().is_empty());
        let a = m.assignment_new(wd, spec("claude"), false, None).unwrap();
        assert!(store.get(&a.id).unwrap().headless);
        let mut agy_spec = spec("agy");
        agy_spec.name = "feed-agy".into();
        let b = m.assignment_new(wd, agy_spec, false, None).unwrap();
        assert!(store.get(&b.id).unwrap().headless);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `/clear` starts a new transcript: the main agent's next hook carries its id, and the
    /// session and its assignment follow it; a subagent's hook does not move them.
    #[test]
    fn a_hook_moves_the_session_to_the_agents_new_conversation() {
        let home = std::env::temp_dir().join(format!("pa-hook-sid-{}", std::process::id()));
        let dir = home.join("proj");
        let agents = dir.join(".protoagent").join("agents.d");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("probe.toml"),
            "name = \"probe\"\nlaunch = \"true\"\n\n[detect]\nkind = \"none\"\n",
        )
        .unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let wd = dir.to_str().unwrap();
        let spec = protoagent_protocol::NewAssignment {
            name: "job".into(),
            agent: "probe".into(),
            ..Default::default()
        };
        let a = m.assignment_new(wd, spec, false, None).unwrap();
        let store = protoagent_core::store::Store::open_in(&home, wd).unwrap();
        let mut stored = store.get(&a.id).unwrap();
        stored.agent_session_id = "old".into();
        store.save(&stored).unwrap();
        let info = SessionInfo {
            workdir: wd.into(),
            agent_session_id: "old".into(),
            ..Default::default()
        };
        let s = Session::new(&a.id, "probe", "true", info, None, &home);
        m.reg
            .sessions
            .write()
            .unwrap()
            .insert(a.id.clone(), Arc::new(s));
        let sid = || {
            let s = m.reg.get(&a.id).unwrap().snapshot().agent_session_id;
            (s, store.get(&a.id).unwrap().agent_session_id)
        };

        m.hook(
            &a.id,
            r#"{"hook_event_name":"SubagentStop","session_id":"sub","agent_id":"x"}"#,
        )
        .unwrap();
        assert_eq!(sid(), ("old".into(), "old".into()));
        m.hook(
            &a.id,
            r#"{"hook_event_name":"UserPromptSubmit","session_id":"new"}"#,
        )
        .unwrap();
        assert_eq!(sid(), ("new".into(), "new".into()));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn rename_sees_a_reserved_name() {
        let home = std::env::temp_dir().join(format!("pa-reserve-{}", std::process::id()));
        let dir = home.join("proj");
        let agents = dir.join(".protoagent").join("agents.d");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("probe.toml"),
            "name = \"probe\"\nlaunch = \"true\"\n\n[detect]\nkind = \"none\"\n",
        )
        .unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let wd = dir.to_str().unwrap();
        let spec = protoagent_protocol::NewAssignment {
            name: "job".into(),
            agent: "probe".into(),
            ..Default::default()
        };
        let a = m.assignment_new(wd, spec, false, None).unwrap();
        // what assignment_create holds while `git worktree add` runs for "twin"
        let store = protoagent_core::store::Store::open_in(&home, wd).unwrap();
        m.assign_lock
            .for_project(&store.workdir)
            .lock()
            .unwrap()
            .insert("twin".into());
        let patch = |n: &str| protoagent_protocol::AssignmentPatch {
            name: Some(n.into()),
            ..Default::default()
        };
        let err = m.assignment_update(wd, &a.id, patch("twin")).unwrap_err();
        assert!(format!("{err:#}").contains("already taken"), "{err:#}");
        assert_eq!(
            m.assignment_update(wd, &a.id, patch("solo")).unwrap().name,
            "solo"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn wait_exit_wakes_on_record() {
        let reg = Registry::new(std::env::temp_dir().join("pa-exit-unused"));
        let r = reg.clone();
        let t = std::thread::spawn(move || r.wait_exit(42, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        reg.record_exit(42, 3);
        assert_eq!(t.join().unwrap(), Some(3));
        assert_eq!(reg.wait_exit(7, Duration::ZERO), None);
    }

    #[test]
    fn delete_removes_stderr_log() {
        let home = std::env::temp_dir().join(format!("pa-del-stderr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let log_path = home.join("logs/abc.log");
        let stderr_path = home.join("logs/abc.stderr");
        std::fs::write(&log_path, b"out").unwrap();
        std::fs::write(&stderr_path, b"err").unwrap();
        m.delete("abc").unwrap();
        assert!(!log_path.exists());
        assert!(!stderr_path.exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn load_persisted_restores_headless_and_kind() {
        let home = std::env::temp_dir().join(format!("pa-load-headless-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join("proj");
        let agents = dir.join(".protoagent").join("agents.d");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("my-agy.toml"),
            "name = \"my-agy\"\nlaunch = \"true\"\n\n[detect]\nkind = \"agy\"\ndb = \"/tmp/unused.db\"\n",
        )
        .unwrap();
        let wd = dir.to_str().unwrap();
        let store = protoagent_core::store::Store::open_in(&home, wd).unwrap();
        let h_assign = Assignment {
            id: "hl-1".into(),
            name: "hl-1".into(),
            agent: "my-agy".into(),
            workdir: wd.into(),
            headless: true,
            ..Default::default()
        };
        let t_assign = Assignment {
            id: "tty-1".into(),
            name: "tty-1".into(),
            agent: "my-agy".into(),
            workdir: wd.into(),
            headless: false,
            ..Default::default()
        };
        store.save(&h_assign).unwrap();
        store.save(&t_assign).unwrap();

        let infos = vec![
            SessionInfo {
                name: "hl-1".into(),
                assignment_id: Some("hl-1".into()),
                workdir: wd.into(),
                profile: Some("my-agy".into()),
                status: Status::Stopped,
                ..Default::default()
            },
            SessionInfo {
                name: "tty-1".into(),
                assignment_id: Some("tty-1".into()),
                workdir: wd.into(),
                profile: Some("my-agy".into()),
                status: Status::Stopped,
                ..Default::default()
            },
        ];
        let sessions_path = protoagent_core::paths::sessions_file(&home);
        std::fs::create_dir_all(sessions_path.parent().unwrap()).unwrap();
        std::fs::write(&sessions_path, serde_json::to_vec(&infos).unwrap()).unwrap();

        let m = Manager::new(home.clone(), std::process::id() as i32);
        m.load_persisted();

        let hl = m.reg.get("hl-1").unwrap();
        assert!(hl.headless);
        assert_eq!(hl.kind, protoagent_core::agent::AgentKind::Agy);
        assert!(!hl.screen_pending.load(Ordering::Relaxed));

        let tty = m.reg.get("tty-1").unwrap();
        assert!(!tty.headless);
        assert_eq!(tty.kind, protoagent_core::agent::AgentKind::Agy);
        assert!(tty.screen_pending.load(Ordering::Relaxed));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn session_write_queues_echo_for_headless_agy() {
        let home = std::env::temp_dir().join(format!("pa-write-echo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let child =
            PtyChild::spawn_pipes("cat", home.to_str().unwrap(), &BTreeMap::new(), |_| {}).unwrap();
        let info = SessionInfo {
            name: "agy-hl".into(),
            workdir: home.to_str().unwrap().into(),
            profile: Some("agy".into()),
            status: Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let s = Arc::new(Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Agy,
            ..Session::new(
                "agy-hl",
                "agy",
                "cat",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        m.reg
            .sessions
            .write()
            .unwrap()
            .insert("agy-hl".into(), Arc::clone(&s));

        let payload = br#"{"event":"user","message":{"content":"hi"}}
"#;
        m.session_write("agy-hl", payload).unwrap();
        assert_eq!(s.echo.lock().unwrap().as_slice(), payload);

        child.close_input();
        child.kill();
        let _ = nix::sys::wait::waitpid(nix::unistd::Pid::from_raw(child.pid), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn custom_profile_family_supports_headless_and_sets_agent_kind() {
        let home = std::env::temp_dir().join(format!("pa-custom-family-{}", std::process::id()));
        let workdir = home.join("proj");
        let agents_dir = workdir.join(".protoagent").join("agents.d");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("work.toml"),
            "name = \"work\"\nfamily = \"claude\"\nlaunch = \"true\"\n\n[detect]\nkind = \"none\"\n",
        )
        .unwrap();

        let m = Manager::new(home.clone(), std::process::id() as i32);
        let spec = protoagent_protocol::NewAssignment {
            name: "custom-hl".into(),
            agent: "work".into(),
            headless: true,
            ..Default::default()
        };
        let a = m
            .assignment_new(workdir.to_str().unwrap(), spec, false, None)
            .expect("custom profile with family = claude must allow headless");
        assert_eq!(a.agent, "work");
        assert!(a.headless);

        let profile = m
            .resolve_profile(workdir.to_str().unwrap(), "work")
            .unwrap();
        let kind = protoagent_core::agent::for_profile(&profile);
        assert_eq!(kind, protoagent_core::agent::AgentKind::Claude);

        let info = SessionInfo {
            id: "i1".into(),
            name: "s1".into(),
            workdir: workdir.to_string_lossy().into_owned(),
            profile: Some("work".into()),
            agent_kind: Some(kind),
            status: Status::Stopped,
            ..Default::default()
        };
        let s = Session::new("s1", "work", "true", info, None, &home);
        assert_eq!(s.kind, protoagent_core::agent::AgentKind::Claude);
        assert_eq!(
            s.snapshot().agent_kind,
            Some(protoagent_core::agent::AgentKind::Claude)
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn session_permission_clears_waiting_msg_and_session_prompt_refuses_above_soft_limit() {
        let home = std::env::temp_dir().join(format!("pa-drv-mgr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &BTreeMap::new(), |_| {}).unwrap();
        let mb = Arc::new(crate::driver_runtime::DriverMailbox::new());
        let info = SessionInfo {
            id: "i1".into(),
            name: "s1".into(),
            workdir: home.to_string_lossy().into_owned(),
            profile: Some("acp".into()),
            status: Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let s = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "s1",
                "acp",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        assert!(s.on_turn(Event::Prompt(Asker::Main, "Allow Delete?".into())));
        assert!(!s.snapshot().waiting_msg.is_empty());
        m.reg
            .sessions
            .write()
            .unwrap()
            .insert("s1".into(), Arc::clone(&s));

        // Permission reply clears waiting_msg on the driver path.
        m.session_permission(
            "s1",
            "r1",
            protoagent_protocol::PermissionDecision::SelectOption {
                option_id: "allow-1".into(),
            },
        )
        .unwrap();
        assert!(
            s.snapshot().waiting_msg.is_empty(),
            "waiting_msg must clear after driver session_permission"
        );

        // Filling stdin past STDIN_USER_SOFT_LIMIT (+ kernel pipe buffer slack) forces
        // session_prompt to return WouldBlock (ERR_BUSY).
        let fill = vec![b'x'; crate::channel::STDIN_USER_SOFT_LIMIT + (256 << 10)];
        child.write(&fill).unwrap();
        let err = m
            .session_prompt("s1", "blocked".into(), vec![])
            .unwrap_err();
        let io = err
            .downcast_ref::<std::io::Error>()
            .expect("expected io::Error");
        assert_eq!(io.kind(), std::io::ErrorKind::WouldBlock);

        child.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn session_prompt_refuses_when_queued_plus_prompt_crosses_soft_limit() {
        let home = std::env::temp_dir().join(format!("pa-drv-prompt-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &BTreeMap::new(), |_| {}).unwrap();
        let mb = Arc::new(crate::driver_runtime::DriverMailbox::new());
        let info = SessionInfo {
            id: "i2".into(),
            name: "s2".into(),
            workdir: home.to_string_lossy().into_owned(),
            profile: Some("acp".into()),
            status: Status::Running,
            pid: child.pid,
            ..Default::default()
        };
        let s = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&mb)),
            ..Session::new(
                "s2",
                "acp",
                "sleep 10",
                info,
                Some(Arc::clone(&child)),
                &home,
            )
        });
        m.reg
            .sessions
            .write()
            .unwrap()
            .insert("s2".into(), Arc::clone(&s));

        // Queue 1.5 MiB (below the 2 MiB soft limit); a 1 MiB prompt would cross 2 MiB.
        let fill = vec![b'x'; (3 * 512) << 10];
        child.write(&fill).unwrap();
        let big_prompt = "a".repeat(1 << 20);
        let err = m.session_prompt("s2", big_prompt, vec![]).unwrap_err();
        let io = err
            .downcast_ref::<std::io::Error>()
            .expect("expected io::Error");
        assert_eq!(io.kind(), std::io::ErrorKind::WouldBlock);
        assert!(
            mb.commands.lock().unwrap().is_empty(),
            "refused prompt must not be enqueued"
        );

        child.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn flush_wire_rings_skips_non_running_sessions_and_acks_running() {
        let home = std::env::temp_dir().join(format!("pa-flush-wire-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);

        let stopped_mb = Arc::new(crate::driver_runtime::DriverMailbox::new());
        let stopped_info = SessionInfo {
            id: "i-stopped".into(),
            name: "stopped".into(),
            workdir: home.to_string_lossy().into_owned(),
            profile: Some("acp".into()),
            status: Status::Stopped,
            ..Default::default()
        };
        let stopped = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&stopped_mb)),
            ..Session::new("stopped", "acp", "true", stopped_info, None, &home)
        });

        let running_mb = Arc::new(crate::driver_runtime::DriverMailbox::new());
        let acked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let running_mb_wake = Arc::clone(&running_mb);
        let acked_wake = Arc::clone(&acked);
        running_mb.set_wake(Arc::new(move || {
            for tx in running_mb_wake.take_wire_flush_acks() {
                acked_wake.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let _ = tx.send(Ok(()));
            }
        }));
        let running_info = SessionInfo {
            id: "i-running".into(),
            name: "running".into(),
            workdir: home.to_string_lossy().into_owned(),
            profile: Some("acp".into()),
            status: Status::Running,
            ..Default::default()
        };
        let running = Arc::new(Session {
            headless: true,
            driver_mailbox: Some(Arc::clone(&running_mb)),
            ..Session::new("running", "acp", "true", running_info, None, &home)
        });

        {
            let mut sessions = m.reg.sessions.write().unwrap();
            sessions.insert("stopped".into(), stopped);
            sessions.insert("running".into(), running);
        }

        let t0 = Instant::now();
        m.flush_wire_rings(Some("stopped")).unwrap();
        m.flush_wire_rings(None).unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "flush_wire_rings waited on stopped session: {:?}",
            t0.elapsed()
        );
        assert!(
            !stopped_mb
                .flush_wire
                .load(std::sync::atomic::Ordering::Acquire),
            "stopped session mailbox must not be touched"
        );
        assert_eq!(acked.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(m.flush_wire_rings(Some("missing")).is_err());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn load_persisted_unknown_exit_code_is_not_decoded_as_signal() {
        let home = std::env::temp_dir().join(format!("pa-load-unknown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let info = SessionInfo {
            name: "a".into(),
            status: Status::Running,
            pid: 999_999,
            ..Default::default()
        };
        std::fs::write(
            protoagent_core::paths::sessions_file(&home),
            serde_json::to_vec(&vec![info]).unwrap(),
        )
        .unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        m.load_persisted();
        let s = m.reg.get("a").unwrap().snapshot();
        assert_eq!(s.status, Status::Stopped);
        assert_eq!(s.exit_code, protoagent_protocol::EXIT_UNKNOWN);
        assert_eq!(protoagent_protocol::exit_signal_name(s.exit_code), None);
        assert_eq!(protoagent_protocol::format_exit_reason(s.exit_code), "-1");
        let _ = std::fs::remove_dir_all(&home);
    }
}
