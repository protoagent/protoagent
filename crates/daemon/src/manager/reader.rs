//! PTY reader thread: log append, screen feed and hub broadcast under `session.log`.
//! Lock-order sensitive: `server.rs::attach_stream` relies on append + broadcast sharing that lock.

use super::*;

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
                // домотают, — один раз собираем из сохранённого лога сессии. Once per
                // session, not per start: later output reaches the extractor live
                if !extractor.history_scanned() {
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
