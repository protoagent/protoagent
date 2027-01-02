//! Background threads: the subreaper (`spawn_reaper`) and the watchdog (budgets, exits).

use super::*;
use crate::lock_order::{self, Ranked};
use crate::registry::{LoopKey, ScopeCache};
use protoagent_core::stats::{IncrementalLoopScan, LoopScan};
use std::collections::HashSet;
use std::sync::atomic::AtomicU64;

static REGISTRIES: Mutex<Vec<(u64, Registry)>> = Mutex::new(Vec::new());
static NEXT_REAPER_ID: AtomicU64 = AtomicU64::new(1);

fn register_reaper(reg: &Registry) -> u64 {
    let id = NEXT_REAPER_ID.fetch_add(1, Ordering::Relaxed);
    REGISTRIES.lock().unwrap().push((id, reg.clone()));
    id
}

pub(super) fn deregister_reaper(id: u64) {
    REGISTRIES.lock().unwrap().retain(|(rid, _)| *rid != id);
}

type DelayedKill = (Instant, Arc<PtyChild>);

/// Schedules `child.kill()` after `delay` on a single lazily-started timer queue thread,
/// avoiding a detached OS thread per exiting session leader.
fn schedule_delayed_kill(child: Arc<PtyChild>, delay: Duration) {
    use std::sync::{mpsc, OnceLock};
    static TX: OnceLock<Option<mpsc::Sender<DelayedKill>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<DelayedKill>();
        match std::thread::Builder::new()
            .name("reaper-kill".into())
            .spawn(move || {
                let mut queue: Vec<DelayedKill> = Vec::new();
                loop {
                    let now = Instant::now();
                    queue.retain(|(deadline, c)| {
                        if *deadline <= now {
                            c.kill();
                            false
                        } else {
                            true
                        }
                    });
                    let next_deadline = queue.iter().map(|(d, _)| *d).min();
                    let msg = match next_deadline {
                        None => match rx.recv() {
                            Ok(item) => Some(item),
                            Err(_) => break,
                        },
                        Some(d) => {
                            match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                                Ok(item) => Some(item),
                                Err(mpsc::RecvTimeoutError::Timeout) => None,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                    };
                    if let Some(item) = msg {
                        queue.push(item);
                    }
                }
            }) {
            Ok(_) => Some(tx),
            Err(e) => {
                dwarn!("daemon", "spawn reaper-kill: {e}");
                None
            }
        }
    });
    if let Some(tx) = tx {
        let _ = tx.send((Instant::now() + delay, child));
    } else {
        child.kill();
    }
}

struct DiskBatch {
    storage_jobs: Vec<(Arc<Session>, String, String)>,
    wt_jobs: Vec<(Arc<Session>, PathBuf)>,
}

impl DiskBatch {
    fn is_empty(&self) -> bool {
        self.storage_jobs.is_empty() && self.wt_jobs.is_empty()
    }
}

struct WatchdogJob {
    session: Arc<Session>,
    cwd: String,
    session_id: String,
}

struct SlowBatch {
    tick: u64,
    jobs: Vec<WatchdogJob>,
}

impl SlowBatch {
    fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
}

const SCOPE_GRACE: Duration = Duration::from_secs(5);
const EXITS_MAX_LEN: usize = 4096;
const EXITS_KEEP_AGE: Duration = Duration::from_secs(30);
const REAPER_IDLE_MIN: Duration = Duration::from_millis(50);
const REAPER_IDLE_MID: Duration = Duration::from_millis(100);
const REAPER_IDLE_MAX: Duration = Duration::from_millis(250);

/// Steps the reaper's `ECHILD` idle sleep: `50ms -> 100ms -> 250ms` cap.
fn next_reaper_backoff(current: Duration) -> Duration {
    if current < REAPER_IDLE_MID {
        REAPER_IDLE_MID
    } else {
        REAPER_IDLE_MAX
    }
}

impl Manager {
    /// Reaper: subreaper + waitpid(-1) — agent children and grandchildren.
    /// Blocking: sleeps until a child exits (polling used to wake the daemon 50 times/sec in vain).
    /// One thread per process, whatever the number of Managers: a wait on any child takes
    /// the children of all of them, so each exit goes to every registered registry (deregistered
    /// on `Manager::drop`).
    pub(super) fn spawn_reaper(&self) {
        static STARTED: std::sync::Once = std::sync::Once::new();
        let id = register_reaper(&self.reg);
        let prev = self.reaper_id.swap(id, Ordering::Relaxed);
        if prev != 0 {
            deregister_reaper(prev);
        }
        STARTED.call_once(|| {
            std::thread::Builder::new()
                .name("reaper".into())
                .spawn(move || {
                    use nix::sys::wait::{waitpid, WaitStatus};
                    use nix::unistd::Pid;
                    let mut idle_backoff = REAPER_IDLE_MIN;
                    loop {
                        // Peek without reaping; children of `protoagent_sys::spawn_own` are left to
                        // their own wait (the peek would see them again until then).
                        let exited = match protoagent_sys::peek_exited() {
                            Ok(Some(pid)) if protoagent_sys::wait_if_own(pid) => {
                                idle_backoff = REAPER_IDLE_MIN;
                                None
                            }
                            Ok(Some(pid)) => match waitpid(Pid::from_raw(pid), None) {
                                Ok(WaitStatus::Exited(pid, code)) => {
                                    idle_backoff = REAPER_IDLE_MIN;
                                    Some((pid, code))
                                }
                                Ok(WaitStatus::Signaled(pid, sig, _)) => {
                                    idle_backoff = REAPER_IDLE_MIN;
                                    Some((pid, -(sig as i32)))
                                }
                                _ => None,
                            },
                            Ok(None) => None,
                            // No children to wait for; waitpid would return ECHILD immediately, so back off.
                            // Steps 50 ms -> 100 ms -> 250 ms cap and resets on any reaped child so short-lived
                            // exits stay snappy while idle daemons wake 5x less often.
                            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                                std::thread::sleep(idle_backoff);
                                idle_backoff = next_reaper_backoff(idle_backoff);
                                None
                            }
                            Err(_) => None,
                        };
                        let Some((pid, code)) = exited else { continue };
                        let registries: Vec<Registry> = REGISTRIES
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|(_, r)| r.clone())
                            .collect();
                        for reg in registries {
                            reg.record_exit(pid.as_raw(), code);
                            // The session leader is gone but its children may still hold the PTY open
                            // (those that ignore SIGHUP: MCP and dev servers): the reader never sees
                            // EOF and the session would stay "running" forever. Same as stop():
                            // SIGTERM the group, SIGKILL whatever is left a second later.
                            let leader = reg.session_by_pid(pid.as_raw()).and_then(|s| {
                                s.child
                                    .lock()
                                    .unwrap()
                                    .clone()
                                    .filter(|c| c.pid == pid.as_raw())
                            });
                            if let Some(child) = leader {
                                child.terminate();
                                schedule_delayed_kill(child, Duration::from_secs(1));
                            }
                        }
                    }
                })
                .ok();
        });
    }

    /// Watchdog: fast 1 s metrics/flush/reclaim/exit-prune loop, handing lightweight 2 s/10 s
    /// transcript & subagent jobs to `"watchdog-slow"` and heavy storage/worktree walks to
    /// `"watchdog-disk"` so slow `dir_size` walks never drop badge or artifact updates.
    pub(super) fn spawn_watchdog(&self) {
        let reg = self.reg.clone();
        let slow_reg = self.reg.clone();
        let shared_servers = Arc::clone(&self.shared_servers);
        let (disk_tx, disk_rx) = std::sync::mpsc::sync_channel::<DiskBatch>(1);
        std::thread::Builder::new()
            .name("watchdog-disk".into())
            .spawn(move || {
                while let Ok(batch) = disk_rx.recv() {
                    for (s, cwd, agent_session_id) in batch.storage_jobs {
                        let ctx = protoagent_core::storage::SessionStorageCtx {
                            cwd: &cwd,
                            agent_session_id: &agent_session_id,
                            detect_dir: &s.detect_dir,
                            detect_db: &s.detect_db,
                        };
                        let entries = protoagent_core::storage::measure(s.kind, &ctx);
                        let legacy = protoagent_core::storage::legacy_tmp(s.kind, &entries);
                        let mut info = s.info.lock().unwrap();
                        info.storage = entries;
                        if let Some((dir, n)) = legacy {
                            info.tmp_dir = dir;
                            info.tmp_bytes = n;
                        }
                    }
                    for (s, dir) in batch.wt_jobs {
                        if dir.is_dir() {
                            let n = protoagent_core::stats::dir_size(&dir);
                            s.info.lock().unwrap().worktree_bytes = n;
                        }
                    }
                }
            })
            .ok();
        let (slow_tx, slow_rx) = std::sync::mpsc::sync_channel::<SlowBatch>(1);
        std::thread::Builder::new()
            .name("watchdog-slow".into())
            .spawn(move || {
                while let Ok(batch) = slow_rx.recv() {
                    let mut badge_changed = false;
                    let mut changed = false;
                    let check_loop = batch.tick % 10 == 0;
                    for job in &batch.jobs {
                        let (badge, arts) = process_slow_job(job, check_loop);
                        badge_changed |= badge;
                        changed |= arts;
                    }
                    // links and PRs come from the transcript, which no PTY read announces: the
                    // clients reload projects when a live session's set changes
                    if changed {
                        slow_reg.projects_changed();
                    } else if badge_changed {
                        slow_reg.notify();
                    }
                }
            })
            .ok();
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || {
                let mut last_metrics_push = Instant::now();
                let mut last_tick = Instant::now();
                for tick in 0u64..=u64::MAX {
                    let now = Instant::now();
                    let elapsed = now.saturating_duration_since(last_tick);
                    last_tick = now;
                    let mut storage_jobs = Vec::new();
                    let mut wt_jobs = Vec::new();
                    let mut jobs = Vec::new();
                    let mut flush_jobs = Vec::new();
                    let mut feed_reclaim_jobs = Vec::new();
                    let mut live_pids = HashSet::new();
                    let mut any_running = false;
                    {
                        // the session's process tree, not just `sh -c` (the agent is its child);
                        // walking all processes (~100 ms/s at hundreds) — only for sessions without a scope
                        let mut usage = None;
                        // a snapshot: /proc reads and the process walk run without the registry
                        // lock, which every request, attach and the reaper wait on
                        let sessions: Vec<Arc<Session>> =
                            reg.sessions.read().unwrap().values().cloned().collect();
                        for s in &sessions {
                            if s.status() != Status::Running {
                                continue;
                            }
                            any_running = true;
                            // release child before peer_control and info: set_status acquires them in reverse order
                            let child_opt = s.child.lock().unwrap().clone();
                            let peer_opt = if child_opt.is_none() {
                                s.peer_control.lock().unwrap().clone()
                            } else {
                                None
                            };
                            let Some(pid) = child_opt
                                .as_ref()
                                .map(|c| c.pid)
                                .or_else(|| peer_opt.as_ref().map(|p| p.pid()))
                            else {
                                continue;
                            };
                            if let Some(mb) = &s.driver_mailbox {
                                mb.request_tick(crate::driver_runtime::now_unix_ms());
                                let stalled_since = child_opt
                                    .as_ref()
                                    .and_then(|c| c.input_stalled_since())
                                    .or_else(|| {
                                        peer_opt.as_ref().and_then(|p| p.input_stalled_since())
                                    });
                                if stalled_since.is_some_and(|since| {
                                    now.saturating_duration_since(since)
                                        >= Duration::from_millis(
                                            crate::channel::STDIN_STALL_TIMEOUT_MS,
                                        )
                                }) {
                                    if let Some(child) = child_opt.as_ref() {
                                        let msg = format!(
                                            "stdin stalled past {} ms, terminating wedged agent",
                                            crate::channel::STDIN_STALL_TIMEOUT_MS
                                        );
                                        dwarn!("daemon", "{}: {msg}", s.name);
                                        let env = protoagent_protocol::events::CanonicalEnvelope {
                                            v: 1,
                                            proto: "acp".into(),
                                            ts_ms: crate::driver_runtime::now_unix_ms(),
                                            scope_id: None,
                                            event:
                                                protoagent_protocol::events::CanonicalEvent::Notice {
                                                    severity: "error".into(),
                                                    message: msg,
                                                },
                                        };
                                        if let Ok(mut line) = serde_json::to_vec(&env) {
                                            line.push(b'\n');
                                            let mut log = s.log.lock().unwrap();
                                            log.append(&line);
                                            log.flush();
                                            s.hub.broadcast_output(&line);
                                        }
                                        mb.request_shutdown();
                                        child.terminate();
                                        schedule_delayed_kill(
                                            Arc::clone(child),
                                            Duration::from_secs(1),
                                        );
                                    } else if let Some(peer) = peer_opt.as_ref() {
                                        dwarn!(
                                            "daemon",
                                            "{}: shared server stdin stalled past {} ms, terminating wedged server",
                                            s.name,
                                            crate::channel::STDIN_STALL_TIMEOUT_MS
                                        );
                                        peer.fail_stalled_server();
                                    }
                                }
                            }
                            live_pids.insert(pid);
                            // own cgroup is more accurate than sid: setsid descendants and tmpfs; otherwise — by sid
                            let scope = cached_scope(
                                &s.scope,
                                pid,
                                SCOPE_GRACE,
                                protoagent_core::stats::own_scope,
                            );
                            let u = scope
                                .as_deref()
                                .and_then(protoagent_core::stats::cgroup_usage)
                                .unwrap_or_else(|| {
                                    usage
                                        .get_or_insert_with(|| {
                                            // child pid = session id (setsid at spawn)
                                            let sids = sessions
                                                .iter()
                                                .filter(|s| s.status() == Status::Running)
                                                .filter_map(|s| s.live_pid())
                                                .collect();
                                            protoagent_core::stats::usage_by_session(&sids)
                                        })
                                        .get(&pid)
                                        .copied()
                                        .unwrap_or_default()
                                });
                            s.rss_kb.store(u.rss_kb, Ordering::Relaxed);
                            s.pids.store(u.pids, Ordering::Relaxed);
                            s.peak_mem_kb.fetch_max(u.rss_kb, Ordering::Relaxed);
                            // max: a process that died without being reaped takes its ticks/bytes with it
                            let prev = s.cpu_ms.fetch_max(u.cpu_ms, Ordering::Relaxed);
                            s.cpu_pct.store(
                                calc_cpu_pct(u.cpu_ms.saturating_sub(prev), elapsed),
                                Ordering::Relaxed,
                            );
                            s.disk_read.fetch_max(u.disk_read, Ordering::Relaxed);
                            s.disk_write.fetch_max(u.disk_write, Ordering::Relaxed);
                            let mut info = s.info.lock().unwrap();
                            info.shmem_kb = u.shmem_kb;
                            info.scope = scope.map(|p| p.display().to_string()).unwrap_or_default();
                            let kind = s.kind;
                            // walking the tree is expensive — once every 10 s and without locks
                            if tick % 10 == 0 && !info.agent_session_id.is_empty() {
                                storage_jobs.push((
                                    Arc::clone(s),
                                    info.cwd().to_string(),
                                    info.agent_session_id.clone(),
                                ));
                            }
                            flush_jobs.push(Arc::clone(s));
                            if s.headless && tick % 10 == 0 {
                                feed_reclaim_jobs.push(Arc::clone(s));
                            }
                            // a worktree may hold a build dir: walk it once a minute
                            if tick % 60 == 0 && !info.cwd.is_empty() {
                                wt_jobs.push((Arc::clone(s), PathBuf::from(&info.cwd)));
                            }
                            // a readdir of a few files; every 2 s keeps "active" (10 s window) fresh
                            if tick % 2 == 0 && should_watch_transcript(kind, &info) {
                                jobs.push(WatchdogJob {
                                    session: Arc::clone(s),
                                    cwd: info.cwd().to_string(),
                                    session_id: info.agent_session_id.clone(),
                                });
                            }
                        }
                    }
                    live_pids.extend(shared_servers.live_pids());
                    reg.prune_exits(EXITS_MAX_LEN, EXITS_KEEP_AGE, &live_pids);
                    // Flush buffered log writes outside `sessions` and `info` locks.
                    for s in flush_jobs {
                        s.log.lock().unwrap().flush();
                    }
                    // Reclaim headless `Feed` after 60 s with zero subscribers.
                    for s in feed_reclaim_jobs {
                        let mut feed = s.feed.lock().unwrap();
                        if s.hub.subscribers() > 0 {
                            s.feed_idle_since.store(0, Ordering::Relaxed);
                        } else if feed.as_ref().is_some_and(|st| !st.has_partial_line()) {
                            let now = protoagent_core::time::unix_now();
                            let since = s.feed_idle_since.load(Ordering::Relaxed);
                            if since == 0 {
                                s.feed_idle_since.store(now, Ordering::Relaxed);
                            } else if now.saturating_sub(since) >= 60 {
                                *feed = None;
                                s.feed_idle_since.store(0, Ordering::Relaxed);
                            }
                        }
                    }
                    let disk_batch = DiskBatch {
                        storage_jobs,
                        wt_jobs,
                    };
                    if !disk_batch.is_empty() {
                        let _ = disk_tx.try_send(disk_batch);
                    }
                    let batch = SlowBatch { tick, jobs };
                    if !batch.is_empty() {
                        let _ = slow_tx.try_send(batch);
                    }
                    if should_notify_watch(any_running, false, last_metrics_push.elapsed()) {
                        // Pure counter ticks wake session-list watchers (coalesced) without
                        // waking `pipeline-watch` or triggering SSH full-list storms when idle.
                        reg.notify_metrics();
                        last_metrics_push = Instant::now();
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
            .ok();
    }
}

fn should_watch_transcript(kind: protoagent_core::agent::AgentKind, info: &SessionInfo) -> bool {
    !info.agent_session_id.is_empty()
        && protoagent_core::backend::backend(kind)
            .transcript()
            .is_some()
}

/// Runs transcript-derived watchdog checks for one session on the `"watchdog-slow"` thread,
/// dispatching path resolution and subagent counting through [`protoagent_core::backend::backend`].
/// Returns `(badge_changed, artifacts_changed)`.
fn process_slow_job(job: &WatchdogJob, check_loop: bool) -> (bool, bool) {
    let s = &job.session;
    let backend = protoagent_core::backend::backend(s.kind);
    let Some(adapter) = backend.transcript() else {
        return (false, false);
    };
    let Some(t) = backend.store().and_then(|st| {
        st.transcript_path_for_detect(&s.detect_dir, &s.detect_db, &job.cwd, &job.session_id)
    }) else {
        return (false, false);
    };
    let mut badge_changed = false;
    if check_loop {
        let md = std::fs::metadata(&t).ok();
        let modified = md.as_ref().and_then(|m| m.modified().ok());
        let idle = modified.and_then(|m| m.elapsed().ok()).unwrap_or_default();
        let key = (modified, md.map_or(0, |m| m.len()));
        let scan = cached_loop_scan(&s.loop_scan, key, |inc| inc.update_file(&t));
        let on = scan.active(idle);
        let interval = scan.interval_secs(idle);
        let mut info = s.info.lock().unwrap();
        if info.loop_active != on || info.loop_interval_secs != interval {
            info.loop_active = on;
            info.loop_interval_secs = interval;
            badge_changed = true;
        }
    }
    if let Some((total, active)) =
        adapter.subagent_counts(&t, &s.detect_db, &job.session_id, Duration::from_secs(10))
    {
        let mut info = s.info.lock().unwrap();
        if info.subagents_total != total || info.subagents_active != active {
            info.subagents_total = total;
            info.subagents_active = active;
            badge_changed = true;
        }
    }
    let arts_changed = artifacts_changed(&s.arts_sig, &t, s.kind, &job.cwd);
    (badge_changed, arts_changed)
}

/// Coalesces metrics-only watch notifications to every 3 s while keeping badge/lifecycle
/// updates immediate and idle daemons silent.
const METRICS_PUSH_INTERVAL: Duration = Duration::from_secs(3);

fn should_notify_watch(any_running: bool, badge_changed: bool, since_push: Duration) -> bool {
    badge_changed || (any_running && since_push >= METRICS_PUSH_INTERVAL)
}

/// CPU usage as a percentage of one core using the actual elapsed interval between samples,
/// so a stalled tick does not inflate `cpu_pct`.
fn calc_cpu_pct(delta_ms: u64, elapsed: Duration) -> u64 {
    let elapsed_ms = elapsed.as_millis() as u64;
    if elapsed_ms == 0 {
        return 0;
    }
    delta_ms.saturating_mul(100) / elapsed_ms
}

/// The scope of the child `pid`, looked up once per process: positive results are cached
/// immediately; negative (`None`) results are cached once `first_seen.elapsed() >= grace`,
/// since right after a spawn `systemd-run` may not have moved the child into it yet.
fn cached_scope(
    cache: &Ranked<Option<ScopeCache>, { lock_order::LEAF }>,
    pid: i32,
    grace: Duration,
    lookup: impl FnOnce(i32) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let now = Instant::now();
    let mut c = cache.lock().unwrap();
    if let Some(entry) = c.as_ref() {
        if entry.pid == pid && entry.settled {
            return entry.path.clone();
        }
    }
    let first_seen = match c.as_ref() {
        Some(entry) if entry.pid == pid => entry.first_seen,
        _ => now,
    };
    let found = lookup(pid);
    let settled = found.is_some() || now.saturating_duration_since(first_seen) >= grace;
    *c = Some(ScopeCache {
        pid,
        path: found.clone(),
        first_seen,
        settled,
    });
    found
}

/// The loop scan of a transcript, updated incrementally only when its `(mtime, len)` changed:
/// a `/loop` session's transcript runs to tens of MB and the badge is checked every 10 s.
fn cached_loop_scan(
    cache: &Ranked<Option<(LoopKey, LoopScan, IncrementalLoopScan)>, { lock_order::LEAF }>,
    key: LoopKey,
    read: impl FnOnce(&mut IncrementalLoopScan) -> LoopScan,
) -> LoopScan {
    let mut guard = cache.lock().unwrap();
    if let Some((cached_key, last, _)) = guard.as_ref() {
        if *cached_key == key {
            return last.clone();
        }
    }
    let mut inc = guard
        .take()
        .map_or_else(IncrementalLoopScan::default, |(_, _, inc)| inc);
    let scan = read(&mut inc);
    *guard = Some((key, scan.clone(), inc));
    scan
}

/// Whether the artifacts of the transcript at `t` differ from the ones `sig` was taken of;
/// the first look only records them (a client loading the project reads them anyway).
fn artifacts_changed(
    sig: &AtomicU64,
    t: &std::path::Path,
    kind: protoagent_core::agent::AgentKind,
    default_cwd: &str,
) -> bool {
    use std::hash::{Hash, Hasher};
    let arts = protoagent_core::project::cached_artifacts_for_kind_in(t, kind, default_cwd)
        .unwrap_or_default();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    arts.hash(&mut h);
    let now = h.finish().max(1);
    let was = sig.swap(now, Ordering::Relaxed);
    was != 0 && was != now
}

/// Claude's tmp dir of a session: under its cwd (a worktree), not the assignment workdir.
#[cfg(test)]
fn claude_tmp_dir(info: &SessionInfo) -> PathBuf {
    protoagent_core::stats::claude_tmp_dir(info.cwd(), &info.agent_session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_transcript_artifact_is_a_change_and_a_quiet_transcript_is_not() {
        let dir = std::env::temp_dir().join(format!("pa-arts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = dir.join("s.jsonl");
        let write = |f: &str| {
            format!(
                r#"{{"type":"assistant","timestamp":"t","message":{{"content":[{{"type":"tool_use","name":"Write","input":{{"file_path":"{f}"}}}}]}}}}"#
            ) + "\n"
        };
        std::fs::write(&t, write("/w/a.md")).unwrap();
        let sig = AtomicU64::default();
        let kind = protoagent_core::agent::AgentKind::Claude;
        assert!(
            !artifacts_changed(&sig, &t, kind, ""),
            "the first look records"
        );
        assert!(!artifacts_changed(&sig, &t, kind, ""), "nothing new");
        let mut f = std::fs::OpenOptions::new().append(true).open(&t).unwrap();
        std::io::Write::write_all(&mut f, write("/w/b.md").as_bytes()).unwrap();
        assert!(artifacts_changed(&sig, &t, kind, ""), "a new file artifact");
        assert!(!artifacts_changed(&sig, &t, kind, ""), "said once");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn claude_paths_follow_the_session_cwd_and_detect_dir() {
        let info = SessionInfo {
            workdir: "/w".into(),
            cwd: "/w/.worktrees/a".into(),
            agent_session_id: "sid".into(),
            ..Default::default()
        };
        assert_eq!(
            claude_tmp_dir(&info),
            protoagent_core::stats::claude_tmp_dir("/w/.worktrees/a", "sid")
        );
        let claude_transcript =
            protoagent_core::backend::backend(protoagent_core::agent::AgentKind::Claude)
                .store()
                .unwrap()
                .transcript_path_for_detect(
                    "/cfg/{dir_dash}",
                    "",
                    info.cwd(),
                    &info.agent_session_id,
                )
                .unwrap();
        assert_eq!(
            claude_transcript,
            protoagent_core::detect::claude_transcript("/cfg/{dir_dash}", "/w/.worktrees/a", "sid")
        );
        assert!(claude_transcript.starts_with("/cfg/"));
    }

    #[test]
    fn loop_scan_is_reread_only_on_a_new_mtime_or_len() {
        let cache = Ranked::new(None);
        let t0 = Some(std::time::UNIX_EPOCH);
        let looping = LoopScan::of(r#"{"name":"CronCreate","input":{"recurring":true}}"#);
        assert_eq!(
            cached_loop_scan(&cache, (t0, 10), |_| looping.clone()),
            looping
        );
        let cached = cached_loop_scan(&cache, (t0, 10), |_| panic!("cached"));
        assert_eq!(cached, looping);
        assert_eq!(
            cached_loop_scan(&cache, (t0, 11), |_| LoopScan::default()),
            LoopScan::default(),
            "grown: read again"
        );
    }

    #[test]
    fn calc_cpu_pct_scales_with_real_elapsed_duration() {
        assert_eq!(calc_cpu_pct(1000, Duration::from_secs(1)), 100);
        assert_eq!(calc_cpu_pct(1000, Duration::from_secs(10)), 10);
        assert_eq!(calc_cpu_pct(2500, Duration::from_secs(1)), 250);
        assert_eq!(calc_cpu_pct(500, Duration::ZERO), 0);
        assert_eq!(calc_cpu_pct(500, Duration::from_micros(500)), 0);
        assert_eq!(
            calc_cpu_pct(u64::MAX, Duration::from_secs(1)),
            u64::MAX / 1000
        );
    }

    #[test]
    fn cached_scope_caches_negative_after_grace_and_resets_on_new_pid() {
        let cache = Ranked::new(None);
        let scope = || Some(PathBuf::from("/sys/fs/cgroup/run-1.scope"));
        let grace = Duration::from_secs(5);

        // Within grace window: None is not yet settled.
        assert_eq!(cached_scope(&cache, 7, grace, |_| None), None);
        assert!(cache.lock().unwrap().as_ref().is_some_and(|e| !e.settled));
        assert_eq!(cached_scope(&cache, 7, grace, |_| scope()), scope());
        assert_eq!(
            cached_scope(&cache, 7, grace, |_| panic!("positive cached")),
            scope()
        );

        // New pid resets cache; after grace expires, None settles and avoids further lookups.
        assert_eq!(cached_scope(&cache, 8, grace, |_| None), None);
        assert!(cache.lock().unwrap().as_ref().is_some_and(|e| !e.settled));
        if let Some(entry) = cache.lock().unwrap().as_mut() {
            entry.first_seen = Instant::now() - grace - Duration::from_millis(10);
        }
        assert_eq!(cached_scope(&cache, 8, grace, |_| None), None);
        assert!(cache.lock().unwrap().as_ref().is_some_and(|e| e.settled));
        assert_eq!(
            cached_scope(&cache, 8, grace, |_| panic!("negative cached")),
            None
        );

        // Another pid resets settled negative cache.
        assert_eq!(cached_scope(&cache, 9, grace, |_| scope()), scope());
    }

    #[test]
    fn watch_notify_coalesces_metrics_and_stays_quiet_when_idle() {
        assert!(!should_notify_watch(false, false, Duration::from_secs(60)));
        assert!(should_notify_watch(false, true, Duration::ZERO));
        assert!(!should_notify_watch(true, false, Duration::from_secs(1)));
        assert!(should_notify_watch(true, false, METRICS_PUSH_INTERVAL));
        assert!(should_notify_watch(true, true, Duration::from_millis(10)));
    }

    #[test]
    fn should_watch_transcript_dispatches_via_backend() {
        use protoagent_core::agent::AgentKind;
        let info = protoagent_protocol::SessionInfo {
            workdir: "/w".into(),
            agent_session_id: "sid-1".into(),
            ..Default::default()
        };
        assert!(should_watch_transcript(AgentKind::Claude, &info));
        assert!(should_watch_transcript(AgentKind::Agy, &info));
        assert!(should_watch_transcript(AgentKind::Codex, &info));
        assert!(!should_watch_transcript(AgentKind::Opencode, &info));
        assert!(!should_watch_transcript(AgentKind::Generic, &info));
        let empty = protoagent_protocol::SessionInfo::default();
        assert!(!should_watch_transcript(AgentKind::Claude, &empty));
        assert!(!should_watch_transcript(AgentKind::Codex, &empty));
    }

    #[test]
    fn process_slow_job_updates_claude_and_codex_and_skips_others() {
        use protoagent_core::agent::AgentKind;
        let root = std::env::temp_dir().join(format!(
            "pa-watchdog-slow-{}-{}",
            std::process::id(),
            protoagent_core::time::unix_now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();

        // Claude session: updates subagent count, loop badge, and artifact signature.
        let cwd = root.join("repo");
        let detect_dir = root
            .join("claude/{dir_dash}")
            .to_string_lossy()
            .into_owned();
        let sid = "claude-sid-1";
        let tr =
            protoagent_core::detect::claude_transcript(&detect_dir, &cwd.to_string_lossy(), sid);
        let sub_dir = protoagent_core::paths::claude_subagents_dir(&tr);
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(sub_dir.join("agent-1.jsonl"), b"{}\n").unwrap();
        let line = r#"{"type":"assistant","timestamp":"t","message":{"content":[{"type":"tool_use","name":"Write","input":{"file_path":"/w/a.md"}},{"type":"tool_use","name":"CronCreate","input":{"cron":"*/15 * * * *","recurring":true}}]}}"#.to_string() + "\n";
        std::fs::write(&tr, line).unwrap();

        let claude_info = SessionInfo {
            workdir: cwd.to_string_lossy().into_owned(),
            agent_session_id: sid.into(),
            ..Default::default()
        };
        let claude_session = Arc::new(Session {
            kind: AgentKind::Claude,
            detect_dir,
            ..Session::new("c1", "claude", "cat", claude_info, None, &home)
        });
        let job = WatchdogJob {
            session: Arc::clone(&claude_session),
            cwd: cwd.to_string_lossy().into_owned(),
            session_id: sid.into(),
        };
        let (badge, arts) = process_slow_job(&job, true);
        assert!(badge, "subagent and loop badges should update");
        assert!(!arts, "first artifact observation only records signature");
        {
            let info = claude_session.info.lock().unwrap();
            assert_eq!(info.subagents_total, 1);
            assert_eq!(info.subagents_active, 1);
            assert!(info.loop_active);
            assert_eq!(info.loop_interval_secs, Some(900));
        }

        // Appending a new file artifact triggers arts_changed on the next pass.
        let mut f = std::fs::OpenOptions::new().append(true).open(&tr).unwrap();
        std::io::Write::write_all(
            &mut f,
            br#"{"type":"assistant","timestamp":"t","message":{"content":[{"type":"tool_use","name":"Write","input":{"file_path":"/w/b.md"}}]}}"#,
        )
        .unwrap();
        std::io::Write::write_all(&mut f, b"\n").unwrap();
        let (badge2, arts2) = process_slow_job(&job, false);
        assert!(!badge2);
        assert!(arts2);

        // Codex session: handles missing rollout cleanly and skips subagent counts when present.
        let codex_dir = root.join("codex");
        let codex_info = SessionInfo {
            workdir: cwd.to_string_lossy().into_owned(),
            agent_session_id: "codex-sid-1".into(),
            ..Default::default()
        };
        let codex_session = Arc::new(Session {
            kind: AgentKind::Codex,
            detect_dir: codex_dir.to_string_lossy().into_owned(),
            ..Session::new("x1", "codex", "cat", codex_info, None, &home)
        });
        let codex_job = WatchdogJob {
            session: Arc::clone(&codex_session),
            cwd: cwd.to_string_lossy().into_owned(),
            session_id: "codex-sid-1".into(),
        };
        assert_eq!(process_slow_job(&codex_job, true), (false, false));

        // OpenCode and Generic are no-ops.
        for kind in [AgentKind::Opencode, AgentKind::Generic] {
            let s = Arc::new(Session {
                kind,
                ..Session::new("g1", "shell", "cat", SessionInfo::default(), None, &home)
            });
            let j = WatchdogJob {
                session: s,
                cwd: String::new(),
                session_id: "sid".into(),
            };
            assert_eq!(process_slow_job(&j, true), (false, false));
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reaper_backoff_steps_and_caps_at_250ms() {
        let mut backoff = REAPER_IDLE_MIN;
        assert_eq!(backoff, Duration::from_millis(50));
        backoff = next_reaper_backoff(backoff);
        assert_eq!(backoff, Duration::from_millis(100));
        backoff = next_reaper_backoff(backoff);
        assert_eq!(backoff, Duration::from_millis(250));
        backoff = next_reaper_backoff(backoff);
        assert_eq!(backoff, Duration::from_millis(250));
    }
}
