//! PTY reader thread: log append, screen feed and hub broadcast under `session.log`.
//! Lock-order sensitive: `server.rs::attach_stream` relies on append + broadcast sharing that lock.

use super::*;

/// A new artifact is written at once; re-seen ones only bump `count` / `last_seen` (TUIs
/// redraw the same links all the time), so those wait for this or the session's end.
const COUNTERS_FLUSH: Duration = Duration::from_secs(60);

/// The extractor is written on a new artifact; re-seen ones wait for `COUNTERS_FLUSH`.
fn flush_due(added: bool, since_flush: Duration) -> bool {
    added || since_flush > COUNTERS_FLUSH
}

/// Feeds the links of the saved log to the extractor, once per session (see the reader).
fn scan_history(
    extractor: &mut protoagent_core::extract::Extractor,
    log: &std::sync::Mutex<crate::log::RotatingLog>,
) {
    if extractor.enabled() && !extractor.history_scanned() {
        if !extractor.artifacts().iter().any(|a| a.hyper) {
            let old = log.lock().unwrap().tail(16 << 20);
            for chunk in old.chunks(64 << 10) {
                extractor.feed(chunk);
            }
            let _ = extractor.flush();
        }
        let _ = extractor.mark_history_scanned();
    }
}

impl Session {
    /// PTY output → log, screen and subscribers; true if it rang the bell.
    /// Headless sessions carry NDJSON, not VT100 escapes, so they skip `Screen`.
    fn record_output(&self, data: &[u8]) -> bool {
        // лог и broadcast под одним локом: attach читает
        // хвост и подписывается атомарно — без дыр и дублей
        let mut log = self.log.lock().unwrap();
        if self.headless {
            log.append(data);
            self.hub.broadcast_output(data);
            return false;
        }
        // before the append: a pending screen is built from the tail,
        // which must not hold these bytes yet
        let mut screen = self.screen_locked(&log);
        log.append(data);
        screen.feed(data);
        self.hub.broadcast_output(data);
        screen.take_bell()
    }
}

/// Extracts the agent's session/conversation ID from a headless `stream-json` `init` line
/// (`agy`: `{"event":"init","conversation_id":"..."}`;
/// `claude`: `{"type":"system","subtype":"init","session_id":"..."}`).
fn headless_init_session_id(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let id = if v["event"].as_str() == Some("init") {
        v["conversation_id"]
            .as_str()
            .or_else(|| v["init"]["conversation_id"].as_str())
    } else if v["type"].as_str() == Some("system") && v["subtype"].as_str() == Some("init") {
        v["session_id"].as_str()
    } else {
        None
    };
    id.filter(|s| !s.is_empty()).map(String::from)
}

/// Scans initial NDJSON lines of a headless session for its `init` event so `agent_session_id`
/// is captured on the first stdout line instead of waiting for filesystem/SQLite discovery.
struct HeadlessInitScanner {
    buf: Vec<u8>,
    done: bool,
}

impl HeadlessInitScanner {
    const MAX_BYTES: usize = 64 << 10;

    fn new(already_known: bool) -> Self {
        Self {
            buf: Vec::new(),
            done: already_known,
        }
    }

    fn feed(&mut self, data: &[u8]) -> Option<String> {
        if self.done {
            return None;
        }
        self.buf.extend_from_slice(data);
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&self.buf[..nl]).into_owned();
            self.buf.drain(..=nl);
            if let Some(sid) = headless_init_session_id(&line) {
                self.done = true;
                self.buf.clear();
                return Some(sid);
            }
        }
        if self.buf.len() > Self::MAX_BYTES {
            self.done = true;
            self.buf.clear();
        }
        None
    }
}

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
        let assign_lock = Arc::clone(&self.assign_lock);
        let mut extractor = if session.headless {
            protoagent_core::extract::Extractor::disabled(session.extracted_path.clone())
        } else {
            match protoagent_core::extract::Extractor::load(
                session.extracted_path.clone(),
                &profile.extract,
            ) {
                Ok(e) => e,
                Err(_) => {
                    protoagent_core::extract::Extractor::disabled(session.extracted_path.clone())
                }
            }
        };
        let mut headless_init = HeadlessInitScanner::new(
            !session.headless || !session.info.lock().unwrap().agent_session_id.is_empty(),
        );
        let mut reader = child.take_reader()?;
        let pid = child.pid;
        std::thread::Builder::new()
            .name(format!("out-{}", session.name))
            .spawn(move || {
                // links of the old history: a TUI redraws them only when scrolled to, so they
                // are collected from the session's saved log. Once per session, not per
                // start: later output reaches the extractor live. A disabled one (a profile
                // whose patterns failed) leaves the history for when the profile is fixed
                scan_history(&mut extractor, &session.log);
                let mut buf = [0u8; 8192];
                let mut since_flush = std::time::Instant::now();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            session.out_bytes.fetch_add(n as u64, Ordering::Relaxed);
                            let bell = session.record_output(&buf[..n]);
                            if session.headless {
                                if let Some(sid) = headless_init.feed(&buf[..n]) {
                                    let recorded = {
                                        let mut info = session.info.lock().unwrap();
                                        if info.agent_session_id.is_empty() {
                                            info.agent_session_id = sid.clone();
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if recorded {
                                        ddebug!(
                                            "daemon",
                                            "{}: headless init captured session_id {}",
                                            session.name,
                                            sid
                                        );
                                        reg.persist();
                                        let workdir = session.workdir.to_string_lossy().to_string();
                                        if let Ok(store) = protoagent_core::store::Store::open_in(
                                            &reg.home, &workdir,
                                        ) {
                                            let _guard = assign_lock.lock().unwrap();
                                            if let Ok(mut a) = store.get(&session.name) {
                                                if a.agent_session_id.is_empty() {
                                                    a.agent_session_id = sid;
                                                    let _ = store.save(&a);
                                                    reg.projects_changed();
                                                }
                                            }
                                        }
                                    }
                                }
                                continue;
                            }
                            let sig = extractor.feed_signals(&buf[..n]);
                            for ev in sig.osc7501 {
                                match ev {
                                    protoagent_core::extract::Osc7501::Query => {
                                        if let Some(child) = session.child.lock().unwrap().as_ref()
                                        {
                                            let _ = child
                                                .write(protoagent_core::extract::OSC7501_REPLY);
                                        }
                                    }
                                    protoagent_core::extract::Osc7501::Status(st) => {
                                        use protoagent_core::extract::OscState;
                                        let turn_ev = match st.state {
                                            OscState::Working => Event::Submit,
                                            OscState::Blocked => {
                                                Event::Prompt(crate::turn::Asker::Main, st.msg)
                                            }
                                            OscState::Done | OscState::Idle | OscState::Error => {
                                                Event::TurnEnd(st.msg)
                                            }
                                            OscState::Clear => Event::Input,
                                        };
                                        if session.on_turn(turn_ev) {
                                            ddebug!(
                                                "state",
                                                "{}: osc7501 {:?}",
                                                session.name,
                                                st.state
                                            );
                                            reg.notify();
                                        }
                                    }
                                }
                            }
                            if (bell || sig.note.is_some())
                                && session
                                    .on_turn(Event::Bell(sig.note.clone().unwrap_or_default()))
                            {
                                ddebug!(
                                    "state",
                                    "{}: waiting by {}",
                                    session.name,
                                    if bell { "BEL" } else { "OSC notification" }
                                );
                                reg.notify();
                            }
                            if flush_due(sig.added, since_flush.elapsed()) {
                                let _ = extractor.flush();
                                since_flush = std::time::Instant::now();
                            }
                            if sig.added {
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
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::extract::Extractor;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pa-reader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A pending screen is built from the log before the new bytes are appended: they show once.
    #[test]
    fn a_pending_screen_sees_new_output_once() {
        let home = temp("screen");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session::new("s", "p", "true", info, None, &home);
        s.log.lock().unwrap().append(b"old ");
        s.screen_pending.store(true, Ordering::Relaxed);
        s.record_output(b"new");
        let text: String = s
            .screen
            .lock()
            .unwrap()
            .styled_tail(24)
            .concat()
            .iter()
            .map(|g| g.text.as_str())
            .collect();
        assert!(
            text.contains("old new") && !text.contains("newnew"),
            "{text:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A re-seen artifact (TUI redraw) does not rewrite extracted.json within the minute.
    #[test]
    fn re_seen_artifacts_wait_for_the_counters_flush() {
        assert!(!flush_due(false, Duration::from_secs(30)));
        assert!(flush_due(true, Duration::ZERO));
        assert!(flush_due(false, COUNTERS_FLUSH + Duration::from_secs(1)));
    }

    /// The saved log is scanned on the first start only; a restart leaves it to live output.
    #[test]
    fn history_is_scanned_on_the_first_start_only() {
        let home = temp("history");
        let path = home.join("s.extracted.json");
        let cfg = protoagent_core::profiles::ExtractCfg {
            enabled: true,
            patterns: vec![protoagent_core::profiles::ExtractPattern {
                regex: r"TICKET-\d+".into(),
                label: "ticket".into(),
            }],
        };
        let log = std::sync::Mutex::new(crate::log::RotatingLog::new(home.join("s"), home.clone()));
        log.lock().unwrap().append(b"see TICKET-1\r\n");
        let mut ex = Extractor::load(path.clone(), &cfg).unwrap();
        scan_history(&mut ex, &log);
        assert_eq!(ex.artifacts().len(), 1);
        log.lock().unwrap().append(b"see TICKET-2\r\n");
        let mut ex = Extractor::load(path, &cfg).unwrap();
        scan_history(&mut ex, &log);
        assert_eq!(ex.artifacts().len(), 1, "second start rescanned the log");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Headless sessions write to the log and hub without touching `Screen` or ringing BEL.
    #[test]
    fn headless_record_output_skips_screen_emulation() {
        let home = temp("headless");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            ..Session::new("h", "claude", "claude", info, None, &home)
        };
        let (_id, rx) = s.hub.subscribe();
        let line = b"{\"type\":\"system\",\"msg\":\"\x07bell\"}\n";
        assert!(!s.record_output(line), "headless ignores terminal BEL");
        assert_eq!(s.log.lock().unwrap().tail(256), line);
        assert!(
            s.screen.lock().unwrap().styled_tail(24).is_empty(),
            "Screen stays untouched"
        );
        let Ok(crate::hub::HubEvent::Output(got)) = rx.try_recv() else {
            panic!("hub still receives headless output");
        };
        assert_eq!(&*got, line);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn headless_init_scanner_captures_agy_and_claude_ids_across_chunks() {
        let mut agy = HeadlessInitScanner::new(false);
        assert_eq!(agy.feed(br#"{"event":"in"#), None);
        assert_eq!(
            agy.feed(b"it\",\"conversation_id\":\"conv-abc\"}\n{\"event\":\"result\"}\n"),
            Some("conv-abc".into())
        );
        // After capturing once, further init lines are ignored.
        assert_eq!(
            agy.feed(b"{\"event\":\"init\",\"conversation_id\":\"conv-other\"}\n"),
            None
        );

        let mut claude = HeadlessInitScanner::new(false);
        assert_eq!(
            claude.feed(b"{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sid-1\"}\n"),
            Some("sid-1".into())
        );

        let mut known = HeadlessInitScanner::new(true);
        assert_eq!(
            known.feed(b"{\"event\":\"init\",\"conversation_id\":\"conv-abc\"}\n"),
            None
        );
    }
}
