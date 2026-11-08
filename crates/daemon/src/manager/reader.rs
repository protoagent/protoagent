//! PTY reader thread: log append, screen feed and hub broadcast under `session.log`.
//! Lock-order sensitive: `server.rs::attach_stream` relies on append + broadcast sharing that lock.

use super::*;

/// A new artifact is written at once; re-seen ones only bump `count` / `last_seen` (TUIs
/// redraw the same links all the time), so those wait for this or the session's end.
const COUNTERS_FLUSH: Duration = Duration::from_secs(60);

impl Manager {
    /// Reader: PTY → лог/hub/экстракция; EOF → финализация.
    pub(super) fn spawn_reader(
        &self,
        session: &Arc<Session>,
        child: &PtyChild,
        profile: &Profile,
    ) -> anyhow::Result<()> {
        let session = Arc::clone(session);
        let reg = self.reg.clone();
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
                // links of the old history: a TUI redraws them only when scrolled to, so they
                // are collected from the session's saved log. Once per session, not per
                // start: later output reaches the extractor live. A disabled one (a profile
                // whose patterns failed) leaves the history for when the profile is fixed
                if extractor.enabled() && !extractor.history_scanned() {
                    if !extractor.artifacts().iter().any(|a| a.hyper) {
                        let old = session.log.lock().unwrap().tail(16 << 20);
                        for chunk in old.chunks(64 << 10) {
                            extractor.feed(chunk);
                        }
                        let _ = extractor.flush();
                    }
                    let _ = extractor.mark_history_scanned();
                }
                let mut buf = [0u8; 8192];
                let mut since_flush = std::time::Instant::now();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            session.out_bytes.fetch_add(n as u64, Ordering::Relaxed);
                            let bell = {
                                // лог и broadcast под одним локом: attach читает
                                // хвост и подписывается атомарно — без дыр и дублей
                                let mut log = session.log.lock().unwrap();
                                // before the append: a pending screen is built from the tail,
                                // which must not hold these bytes yet
                                let mut screen = session.screen_locked(&log);
                                log.append(&buf[..n]);
                                screen.feed(&buf[..n]);
                                session.hub.broadcast_output(&buf[..n]);
                                screen.take_bell()
                            };
                            let (added, note) = extractor.feed_notify(&buf[..n]);
                            // between turns a bell only says the turn ended, the hook knows more
                            if (bell || note.is_some())
                                && !session.info.lock().unwrap().idle
                                && session.set_waiting(Some(note.as_deref().unwrap_or("")))
                            {
                                eprintln!(
                                    "[state] {}: waiting by {}",
                                    session.name,
                                    if bell { "BEL" } else { "OSC notification" }
                                );
                                reg.notify();
                            }
                            if added || since_flush.elapsed() > COUNTERS_FLUSH {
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
                let code = reg
                    .wait_exit(pid, Duration::from_millis(1500))
                    .unwrap_or(-1);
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
}
