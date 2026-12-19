//! Background threads: the subreaper (`spawn_reaper`) and the watchdog (budgets, exits).

use super::*;
use crate::lock_order::{self, Ranked};
use crate::registry::LoopKey;
use protoagent_core::stats::{IncrementalLoopScan, LoopScan};
use std::sync::atomic::AtomicU64;

impl Manager {
    /// Reaper: subreaper + waitpid(-1) — agent children and grandchildren.
    /// Blocking: sleeps until a child exits (polling used to wake the daemon 50 times/sec in vain).
    /// One thread per process, whatever the number of Managers: a wait on any child takes
    /// the children of all of them, so each exit goes to every registered registry (the one
    /// whose session it was finds its pid; the others keep an unused code until pruning).
    pub(super) fn spawn_reaper(&self) {
        static REGISTRIES: Mutex<Vec<Registry>> = Mutex::new(Vec::new());
        static STARTED: std::sync::Once = std::sync::Once::new();
        REGISTRIES.lock().unwrap().push(self.reg.clone());
        STARTED.call_once(|| {
            std::thread::Builder::new()
                .name("reaper".into())
                .spawn(move || {
                    use nix::sys::wait::{waitpid, WaitStatus};
                    use nix::unistd::Pid;
                    loop {
                        // Peek without reaping; children of `protoagent_sys::spawn_own` are left to
                        // their own wait (the peek would see them again until then).
                        let exited = match protoagent_sys::peek_exited() {
                            Ok(Some(pid)) if protoagent_sys::wait_if_own(pid) => None,
                            Ok(Some(pid)) => match waitpid(Pid::from_raw(pid), None) {
                                Ok(WaitStatus::Exited(pid, code)) => Some((pid, code)),
                                Ok(WaitStatus::Signaled(pid, sig, _)) => Some((pid, -(sig as i32))),
                                _ => None,
                            },
                            Ok(None) => None,
                            // no children — nothing to wait for; waitpid would return immediately, so sleep.
                            // 500 ms < the reader's 1500 ms wait for the code (`Registry::wait_exit`)
                            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {
                                std::thread::sleep(Duration::from_millis(500));
                                None
                            }
                            Err(_) => None,
                        };
                        let Some((pid, code)) = exited else { continue };
                        let registries = REGISTRIES.lock().unwrap().clone();
                        for reg in registries {
                            reg.record_exit(pid.as_raw(), code);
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
                    }
                })
                .ok();
        });
    }

    /// Watchdog: memory peaks, prune exits.
    pub(super) fn spawn_watchdog(&self) {
        let reg = self.reg.clone();
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || {
                let mut last_metrics_push = std::time::Instant::now();
                for tick in 0u64..=u64::MAX {
                    let mut storage_jobs = Vec::new();
                    let mut wt_jobs = Vec::new();
                    let mut sub_jobs = Vec::new();
                    let mut sub_agy_jobs = Vec::new();
                    let mut codex_jobs = Vec::new();
                    let mut loop_jobs = Vec::new();
                    let mut art_jobs = Vec::new();
                    let mut flush_jobs = Vec::new();
                    let mut feed_reclaim_jobs = Vec::new();
                    let mut any_running = false;
                    let mut badge_changed = false;
                    {
                        // the session's process tree, not just `sh -c` (the agent is its child);
                        // walking all processes (~100 ms/s at hundreds) — only for sessions without a scope
                        let mut usage = None;
                        // a snapshot: /proc reads and the process walk run without the registry
                        // lock, which every request, attach and the reaper wait on
                        let sessions: Vec<Arc<Session>> =
                            reg.sessions.lock().unwrap().values().cloned().collect();
                        for s in &sessions {
                            if s.status() != Status::Running {
                                continue;
                            }
                            any_running = true;
                            // release child before info: set_status acquires them in the reverse order
                            let Some(pid) = s.child.lock().unwrap().as_ref().map(|c| c.pid) else {
                                continue;
                            };
                            // own cgroup is more accurate than sid: setsid descendants and tmpfs; otherwise — by sid
                            let scope =
                                cached_scope(&s.scope, pid, protoagent_core::stats::own_scope);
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
                                                .filter_map(|s| {
                                                    s.child.lock().unwrap().as_ref().map(|c| c.pid)
                                                })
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
                            // tick once per second: Δms/10 = % of one core
                            s.cpu_pct
                                .store(u.cpu_ms.saturating_sub(prev) / 10, Ordering::Relaxed);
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
                            if tick % 2 == 0 && !info.agent_session_id.is_empty() {
                                match transcript_spec_for(kind, &s.detect_dir, &s.detect_db, &info)
                                {
                                    WatchdogTranscriptSpec::Claude {
                                        transcript: t,
                                        subagents_dir,
                                    } => {
                                        sub_jobs.push((Arc::clone(s), subagents_dir));
                                        art_jobs.push((
                                            Arc::clone(s),
                                            t.clone(),
                                            protoagent_core::extract::TranscriptFormat::Claude,
                                        ));
                                        if tick % 10 == 0 {
                                            loop_jobs.push((Arc::clone(s), t));
                                        }
                                    }
                                    WatchdogTranscriptSpec::Agy {
                                        transcript: t,
                                        summaries_db,
                                        session_id,
                                    } => {
                                        sub_agy_jobs.push((
                                            Arc::clone(s),
                                            summaries_db,
                                            session_id,
                                        ));
                                        art_jobs.push((
                                            Arc::clone(s),
                                            t.clone(),
                                            protoagent_core::extract::TranscriptFormat::Agy,
                                        ));
                                        if tick % 10 == 0 {
                                            loop_jobs.push((Arc::clone(s), t));
                                        }
                                    }
                                    WatchdogTranscriptSpec::Codex {
                                        detect_dir,
                                        session_id,
                                    } => {
                                        codex_jobs.push((Arc::clone(s), detect_dir, session_id));
                                    }
                                    WatchdogTranscriptSpec::None => {}
                                }
                            }
                        }
                        let mut exits = reg.exits.0.lock().unwrap();
                        if exits.len() > 4096 {
                            exits.clear();
                        }
                    }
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
                    for (s, cwd, agent_session_id) in storage_jobs {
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
                    for (s, dir) in wt_jobs {
                        if dir.is_dir() {
                            let n = protoagent_core::stats::dir_size(&dir);
                            s.info.lock().unwrap().worktree_bytes = n;
                        }
                    }
                    for (s, detect_dir, sid) in codex_jobs {
                        if let Some(t) =
                            protoagent_core::detect::codex_transcript_in(&detect_dir, &sid)
                        {
                            art_jobs.push((
                                Arc::clone(&s),
                                t.clone(),
                                protoagent_core::extract::TranscriptFormat::Codex,
                            ));
                            if tick % 10 == 0 {
                                loop_jobs.push((s, t));
                            }
                        }
                    }
                    for (s, t) in loop_jobs {
                        let md = std::fs::metadata(&t).ok();
                        let modified = md.as_ref().and_then(|m| m.modified().ok());
                        let idle = modified.and_then(|m| m.elapsed().ok()).unwrap_or_default();
                        let key = (modified, md.map_or(0, |m| m.len()));
                        let on = cached_loop_scan(&s.loop_scan, key, |inc| inc.update_file(&t))
                            .active(idle);
                        let mut info = s.info.lock().unwrap();
                        if info.loop_active != on {
                            info.loop_active = on;
                            badge_changed = true;
                        }
                    }
                    for (s, dir) in sub_jobs {
                        let (total, active) =
                            protoagent_core::stats::subagent_counts(&dir, Duration::from_secs(10));
                        let mut info = s.info.lock().unwrap();
                        if info.subagents_total != total || info.subagents_active != active {
                            info.subagents_total = total;
                            info.subagents_active = active;
                            badge_changed = true;
                        }
                    }
                    for (s, db, parent_id) in sub_agy_jobs {
                        let (total, active) = protoagent_core::detect::agy_subagent_counts(
                            &db.to_string_lossy(),
                            &parent_id,
                            Duration::from_secs(10),
                        );
                        let mut info = s.info.lock().unwrap();
                        if info.subagents_total != total || info.subagents_active != active {
                            info.subagents_total = total;
                            info.subagents_active = active;
                            badge_changed = true;
                        }
                    }
                    // links and PRs come from the transcript, which no PTY read announces: the
                    // clients reload projects when a live session's set changes
                    let mut changed = false;
                    for (s, t, fmt) in art_jobs {
                        changed |= artifacts_changed(&s.arts_sig, &t, fmt);
                    }
                    if changed {
                        reg.projects_changed();
                        last_metrics_push = std::time::Instant::now();
                    } else if should_notify_watch(
                        any_running,
                        badge_changed,
                        last_metrics_push.elapsed(),
                    ) {
                        // lifecycle/turn/badge changes push immediately; pure counter ticks
                        // (rss_kb, cpu_ms, out_bytes) are coalesced to avoid 1 Hz full-list
                        // broadcasts over SSH tunnels, and an idle daemon stays quiet
                        reg.notify();
                        last_metrics_push = std::time::Instant::now();
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
            .ok();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WatchdogTranscriptSpec {
    Claude {
        transcript: PathBuf,
        subagents_dir: PathBuf,
    },
    Agy {
        transcript: PathBuf,
        summaries_db: PathBuf,
        session_id: String,
    },
    Codex {
        detect_dir: String,
        session_id: String,
    },
    None,
}

fn transcript_spec_for(
    kind: protoagent_core::agent::AgentKind,
    detect_dir: &str,
    detect_db: &str,
    info: &protoagent_protocol::SessionInfo,
) -> WatchdogTranscriptSpec {
    if info.agent_session_id.is_empty() {
        return WatchdogTranscriptSpec::None;
    }
    match kind {
        protoagent_core::agent::AgentKind::Claude => {
            let transcript = transcript(detect_dir, info);
            let subagents_dir = protoagent_core::paths::claude_subagents_dir(&transcript);
            WatchdogTranscriptSpec::Claude {
                transcript,
                subagents_dir,
            }
        }
        protoagent_core::agent::AgentKind::Agy => {
            let data_dir = protoagent_core::detect::agy_data_dir_from_db(detect_db);
            let transcript = data_dir
                .join("brain")
                .join(&info.agent_session_id)
                .join(".system_generated/logs/transcript.jsonl");
            WatchdogTranscriptSpec::Agy {
                transcript,
                summaries_db: data_dir.join("conversation_summaries.db"),
                session_id: info.agent_session_id.clone(),
            }
        }
        protoagent_core::agent::AgentKind::Codex => WatchdogTranscriptSpec::Codex {
            detect_dir: detect_dir.to_string(),
            session_id: info.agent_session_id.clone(),
        },
        protoagent_core::agent::AgentKind::Opencode
        | protoagent_core::agent::AgentKind::Generic => WatchdogTranscriptSpec::None,
    }
}

/// Coalesces metrics-only watch notifications to every 3 s while keeping badge/lifecycle
/// updates immediate and idle daemons silent.
const METRICS_PUSH_INTERVAL: Duration = Duration::from_secs(3);

fn should_notify_watch(any_running: bool, badge_changed: bool, since_push: Duration) -> bool {
    badge_changed || (any_running && since_push >= METRICS_PUSH_INTERVAL)
}

/// The scope of the child `pid`, looked up once per process: only a found scope is kept, since
/// right after a spawn `systemd-run` may not have moved the child into it yet.
fn cached_scope(
    cache: &Ranked<Option<(i32, PathBuf)>, { lock_order::LEAF }>,
    pid: i32,
    lookup: impl FnOnce(i32) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let mut c = cache.lock().unwrap();
    if let Some((p, path)) = c.as_ref() {
        if *p == pid {
            return Some(path.clone());
        }
    }
    let found = lookup(pid);
    *c = found.clone().map(|path| (pid, path));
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
            return *last;
        }
    }
    let mut inc = guard
        .take()
        .map_or_else(IncrementalLoopScan::default, |(_, _, inc)| inc);
    let scan = read(&mut inc);
    *guard = Some((key, scan, inc));
    scan
}

/// Whether the artifacts of the transcript at `t` differ from the ones `sig` was taken of;
/// the first look only records them (a client loading the project reads them anyway).
fn artifacts_changed(
    sig: &AtomicU64,
    t: &std::path::Path,
    format: protoagent_core::extract::TranscriptFormat,
) -> bool {
    use std::hash::{Hash, Hasher};
    let arts = protoagent_core::project::cached_artifacts_for(t, format).unwrap_or_default();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // Artifact has no Hash: its wire form stands in
    serde_json::to_string(&arts)
        .unwrap_or_default()
        .hash(&mut h);
    let now = h.finish().max(1);
    let was = sig.swap(now, Ordering::Relaxed);
    was != 0 && was != now
}

/// Claude's tmp dir of a session: under its cwd (a worktree), not the assignment workdir.
#[cfg(test)]
fn claude_tmp_dir(info: &SessionInfo) -> PathBuf {
    protoagent_core::stats::claude_tmp_dir(info.cwd(), &info.agent_session_id)
}

/// A session's transcript under its profile's `detect.dir`, in its cwd.
fn transcript(detect_dir: &str, info: &SessionInfo) -> PathBuf {
    protoagent_core::detect::claude_transcript(detect_dir, info.cwd(), &info.agent_session_id)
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
        let fmt = protoagent_core::extract::TranscriptFormat::Claude;
        assert!(!artifacts_changed(&sig, &t, fmt), "the first look records");
        assert!(!artifacts_changed(&sig, &t, fmt), "nothing new");
        let mut f = std::fs::OpenOptions::new().append(true).open(&t).unwrap();
        std::io::Write::write_all(&mut f, write("/w/b.md").as_bytes()).unwrap();
        assert!(artifacts_changed(&sig, &t, fmt), "a new file artifact");
        assert!(!artifacts_changed(&sig, &t, fmt), "said once");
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
        assert_eq!(
            transcript("/cfg/{dir_dash}", &info),
            protoagent_core::detect::claude_transcript("/cfg/{dir_dash}", "/w/.worktrees/a", "sid")
        );
        assert!(transcript("/cfg/{dir_dash}", &info).starts_with("/cfg/"));
    }

    #[test]
    fn loop_scan_is_reread_only_on_a_new_mtime_or_len() {
        let cache = Ranked::new(None);
        let t0 = Some(std::time::UNIX_EPOCH);
        let looping = LoopScan::of(r#"{"name":"CronCreate","input":{"recurring":true}}"#);
        assert_eq!(cached_loop_scan(&cache, (t0, 10), |_| looping), looping);
        let cached = cached_loop_scan(&cache, (t0, 10), |_| panic!("cached"));
        assert_eq!(cached, looping);
        assert_eq!(
            cached_loop_scan(&cache, (t0, 11), |_| LoopScan::default()),
            LoopScan::default(),
            "grown: read again"
        );
    }

    #[test]
    fn cached_scope_keeps_only_a_found_scope_per_pid() {
        let cache = Ranked::new(None);
        let scope = || Some(PathBuf::from("/sys/fs/cgroup/run-1.scope"));
        assert_eq!(cached_scope(&cache, 7, |_| None), None);
        assert!(
            cache.lock().unwrap().is_none(),
            "not moved into its scope yet: ask again"
        );
        assert_eq!(cached_scope(&cache, 7, |_| scope()), scope());
        let cached = cached_scope(&cache, 7, |_| panic!("cached"));
        assert_eq!(cached, scope());
        assert_eq!(
            cached_scope(&cache, 8, |_| None),
            None,
            "a restart is a new process"
        );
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
    fn transcript_spec_for_handles_every_agent_kind() {
        use protoagent_core::agent::AgentKind;
        let info = protoagent_protocol::SessionInfo {
            workdir: "/w".into(),
            agent_session_id: "sid-1".into(),
            ..Default::default()
        };
        assert!(matches!(
            transcript_spec_for(AgentKind::Claude, "", "", &info),
            WatchdogTranscriptSpec::Claude { .. }
        ));
        assert!(matches!(
            transcript_spec_for(AgentKind::Agy, "", "/tmp/conversation_summaries.db", &info),
            WatchdogTranscriptSpec::Agy { .. }
        ));
        assert_eq!(
            transcript_spec_for(AgentKind::Codex, "/codex", "", &info),
            WatchdogTranscriptSpec::Codex {
                detect_dir: "/codex".into(),
                session_id: "sid-1".into(),
            }
        );
        assert_eq!(
            transcript_spec_for(AgentKind::Opencode, "", "", &info),
            WatchdogTranscriptSpec::None
        );
        assert_eq!(
            transcript_spec_for(AgentKind::Generic, "", "", &info),
            WatchdogTranscriptSpec::None
        );
        let empty = protoagent_protocol::SessionInfo::default();
        assert_eq!(
            transcript_spec_for(AgentKind::Codex, "/codex", "", &empty),
            WatchdogTranscriptSpec::None
        );
    }
}
