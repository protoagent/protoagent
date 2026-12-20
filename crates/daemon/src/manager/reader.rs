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
    log: &crate::lock_order::Ranked<crate::log::RotatingLog, { crate::lock_order::LOG }>,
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
    #[cfg(test)]
    fn record_output(&self, data: &[u8]) -> bool {
        self.record_output_with(data, None).0
    }

    /// PTY/pipe output → log, feed/screen and subscribers. For headless sessions with an active
    /// `Feed`, parses each NDJSON line once for both `Feed` and `headless_scan`.
    fn record_output_with(
        &self,
        data: &[u8],
        mut headless_scan: Option<&mut HeadlessStreamScanner>,
    ) -> (bool, Vec<HeadlessEvent>) {
        // log and broadcast under the same lock: attach reads
        // the tail and subscribes atomically — no gaps or duplicates
        let mut log = self.log.lock().unwrap();
        if self.headless {
            // the user's lines the agent does not echo go in before its next whole line
            if self.at_line_start.load(Ordering::Relaxed) {
                let echo = std::mem::take(&mut *self.echo.lock().unwrap());
                if !echo.is_empty() {
                    log.append(&echo);
                    self.feed_output(&echo);
                    self.hub.broadcast_output(&echo);
                }
            }
            log.append(data);
            let mut events = Vec::new();
            let consumed = if let Some(scan) = headless_scan.as_deref_mut() {
                if let Some(proto) = scan.protocol {
                    self.feed_output_with(data, |ev| {
                        if let Some(e) = proto.parse_event_value(ev, !scan.init_known) {
                            if matches!(e, HeadlessEvent::Init(_)) {
                                scan.init_known = true;
                            }
                            events.push(e);
                        }
                    })
                } else {
                    self.feed_output(data);
                    true
                }
            } else {
                self.feed_output(data);
                false
            };
            self.hub.broadcast_output(data);
            if let Some(&last) = data.last() {
                self.at_line_start.store(last == b'\n', Ordering::Relaxed);
            }
            if consumed {
                if let Some(scan) = headless_scan {
                    scan.reset_partial();
                }
            } else {
                drop(log);
                if let Some(scan) = headless_scan {
                    events = scan.feed(data);
                }
            }
            return (false, events);
        }
        // before the append: a pending screen is built from the tail,
        // which must not hold these bytes yet
        let mut screen = self.screen_locked(&mut log);
        log.append(data);
        screen.feed(data);
        self.hub.broadcast_output(data);
        (screen.take_bell(), Vec::new())
    }
}

use protoagent_core::backend::{backend, HeadlessEvent, HeadlessProtocol};

/// Incrementally scans NDJSON lines from a headless session's stdout pipe for `init`
/// (`agent_session_id` capture) and turn start/end transitions (`Event::Submit` / `Event::TurnEnd`).
struct HeadlessStreamScanner {
    protocol: Option<&'static dyn HeadlessProtocol>,
    buf: Vec<u8>,
    init_known: bool,
    discarding_line: bool,
}

impl HeadlessStreamScanner {
    /// Drop single NDJSON lines larger than this so memory stays bounded. Large: a dropped
    /// `can_use_tool` (a Write of a big file) would leave its turn waiting for good.
    const MAX_LINE_BYTES: usize = 64 << 20;
    /// Shrink `buf` back down after clearing a huge line so peak memory does not stick forever.
    const SHRINK_BYTES: usize = 256 << 10;

    fn clear_buf(&mut self) {
        self.buf.clear();
        if self.buf.capacity() > Self::SHRINK_BYTES {
            self.buf.shrink_to(0);
        }
    }

    fn reset_partial(&mut self) {
        self.clear_buf();
        self.discarding_line = false;
    }

    fn new(kind: protoagent_core::agent::AgentKind, init_known: bool) -> Self {
        Self {
            protocol: backend(kind).headless(),
            buf: Vec::new(),
            init_known,
            discarding_line: false,
        }
    }

    fn feed(&mut self, data: &[u8]) -> Vec<HeadlessEvent> {
        let Some(protocol) = self.protocol else {
            return Vec::new();
        };
        let mut events = Vec::new();
        let mut rest = data;
        while !rest.is_empty() {
            if self.discarding_line {
                if let Some(nl) = rest.iter().position(|&b| b == b'\n') {
                    self.discarding_line = false;
                    rest = &rest[nl + 1..];
                } else {
                    break;
                }
            }
            if let Some(nl) = rest.iter().position(|&b| b == b'\n') {
                if self.buf.len() + nl <= Self::MAX_LINE_BYTES {
                    self.buf.extend_from_slice(&rest[..nl]);
                    let line = String::from_utf8_lossy(&self.buf);
                    if let Some(ev) = protocol.parse_event(&line, !self.init_known) {
                        if matches!(ev, HeadlessEvent::Init(_)) {
                            self.init_known = true;
                        }
                        events.push(ev);
                    }
                    drop(line);
                    self.clear_buf();
                } else {
                    self.clear_buf();
                }
                rest = &rest[nl + 1..];
            } else if self.buf.len() + rest.len() > Self::MAX_LINE_BYTES {
                self.clear_buf();
                self.discarding_line = true;
                break;
            } else {
                self.buf.extend_from_slice(rest);
                break;
            }
        }
        events
    }
}

impl Manager {
    /// Reader: PTY → log/hub/extraction; EOF → finalization.
    pub(super) fn spawn_reader(
        &self,
        session: &Arc<Session>,
        child: &PtyChild,
        profile: &Profile,
    ) -> anyhow::Result<()> {
        let session = Arc::clone(session);
        let reg = self.reg.clone();
        let assign_lock = self.assign_lock.clone();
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
        let mut headless_scan = HeadlessStreamScanner::new(
            session.kind,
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
                            let (bell, headless_events) =
                                session.record_output_with(&buf[..n], Some(&mut headless_scan));
                            if session.headless {
                                for ev in headless_events {
                                    match ev {
                                        HeadlessEvent::Init(sid) => {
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
                                                let workdir =
                                                    session.workdir.to_string_lossy().to_string();
                                                if let Ok(store) =
                                                    protoagent_core::store::Store::open_in(
                                                        &reg.home, &workdir,
                                                    )
                                                {
                                                    let proj_lock =
                                                        assign_lock.for_project(&store.workdir);
                                                    let mut changed = false;
                                                    {
                                                        let _guard = proj_lock.lock().unwrap();
                                                        if let Ok(mut a) = store.get(&session.name)
                                                        {
                                                            if a.agent_session_id.is_empty() {
                                                                a.agent_session_id = sid;
                                                                let _ = store.save(&a);
                                                                changed = true;
                                                            }
                                                        }
                                                    }
                                                    if changed {
                                                        reg.projects_changed();
                                                    }
                                                }
                                            }
                                        }
                                        HeadlessEvent::TurnStart => {
                                            if session.on_turn(Event::Submit) {
                                                ddebug!(
                                                    "state",
                                                    "{}: headless stream-json turn start",
                                                    session.name
                                                );
                                                reg.notify();
                                            }
                                        }
                                        HeadlessEvent::Ask(id, tool) => {
                                            session.asks.lock().unwrap().insert(id);
                                            let msg = format!("Allow {tool}?");
                                            if session.on_turn(Event::Prompt(Asker::Main, msg)) {
                                                reg.notify();
                                            }
                                        }
                                        HeadlessEvent::Cancel(id) => {
                                            session.asks.lock().unwrap().remove(&id);
                                        }
                                        HeadlessEvent::Reply(id, r) => {
                                            // a reply nobody waits for (timed out) is dropped
                                            let tx = session.replies.lock().unwrap().remove(&id);
                                            if let Some(tx) = tx {
                                                let _ = tx.send(r);
                                            }
                                        }
                                        HeadlessEvent::TurnEnd(msg) => {
                                            if session.on_turn(Event::TurnEnd(msg)) {
                                                ddebug!(
                                                    "state",
                                                    "{}: headless stream-json turn end",
                                                    session.name
                                                );
                                                reg.notify();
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
                                        // Clone the Arc and drop the Session::child lock in a
                                        // separate statement before the blocking PTY write (in
                                        // Rust 2021, a temporary guard inside `if let` lives for
                                        // the whole block).
                                        let child = session.child.lock().unwrap().clone();
                                        if let Some(child) = child {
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
                session.finalize_with(code, |status| {
                    let _ = protoagent_core::stats::append_run(
                        &session.stats_path,
                        &protoagent_core::stats::Run {
                            started,
                            finished: protoagent_protocol::now_rfc3339(),
                            exit_code: code,
                            peak_mem_kb: session.peak_mem_kb.load(Ordering::Relaxed),
                            out_bytes: session.out_bytes.load(Ordering::Relaxed),
                            cpu_ms: session.cpu_ms.load(Ordering::Relaxed),
                            reason: status.as_str().into(),
                        },
                    );
                });
                reg.unregister_pid(pid, &session);
                reg.persist(); // stopped/failed sessions are not resumed on the next start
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
            .as_ref()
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
        let log = crate::lock_order::Ranked::new(crate::log::RotatingLog::new(
            home.join("s"),
            home.clone(),
        ));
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

    /// The user's line to an agent that does not echo it goes into the output before the
    /// agent's next whole line, never inside a line; Claude echoes itself, so nothing is added.
    #[test]
    fn an_unechoed_input_goes_in_at_a_line_boundary() {
        let home = temp("echo");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Agy,
            ..Session::new("a", "agy", "agy", info.clone(), None, &home)
        };
        s.record_output(b"{\"event\":\"in");
        s.queue_echo(b"{\"event\":\"user\"}\n");
        s.record_output(b"it\"}\n");
        s.record_output(b"{\"event\":\"step_update\"}\n");
        let log = s.log.lock().unwrap().tail(4096);
        assert_eq!(
            String::from_utf8_lossy(&log),
            "{\"event\":\"init\"}\n{\"event\":\"user\"}\n{\"event\":\"step_update\"}\n"
        );
        let claude = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Claude,
            ..Session::new("c", "claude", "claude", info, None, &home)
        };
        claude.queue_echo(b"x\n");
        assert!(claude.echo.lock().unwrap().is_empty());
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
            s.screen.lock().unwrap().is_none(),
            "headless session never allocates Screen"
        );
        let Ok(crate::hub::HubEvent::Output(got)) = rx.try_recv() else {
            panic!("hub still receives headless output");
        };
        assert_eq!(&*got, line);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn headless_stream_scanner_sees_questions_and_their_cancel() {
        let mut claude =
            HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Claude, true);
        assert_eq!(
            claude.feed(
                b"{\"type\":\"control_request\",\"request_id\":\"r1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\"}}\n\
                  {\"type\":\"control_request\",\"request_id\":\"r2\",\"request\":{\"subtype\":\"other\"}}\n\
                  {\"type\":\"control_cancel_request\",\"request_id\":\"r1\"}\n"
            ),
            vec![
                HeadlessEvent::Ask("r1".into(), "Bash".into()),
                HeadlessEvent::Cancel("r1".into()),
            ]
        );
    }

    #[test]
    fn headless_stream_scanner_captures_init_and_turn_events_across_chunks() {
        let mut agy = HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Agy, false);
        assert!(agy.feed(br#"{"event":"in"#).is_empty());
        assert_eq!(
            agy.feed(
                b"it\",\"conversation_id\":\"conv-abc\"}\n\
                  {\"event\":\"user\",\"message\":{\"content\":\"hi\"}}\n\
                  {\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"All set.\\nMore\"}}\n"
            ),
            vec![
                HeadlessEvent::Init("conv-abc".into()),
                HeadlessEvent::TurnStart,
                HeadlessEvent::TurnEnd("All set.".into()),
            ]
        );
        // After capturing init once, further init lines are ignored while turn events keep working.
        assert_eq!(
            agy.feed(
                b"{\"event\":\"init\",\"conversation_id\":\"conv-other\"}\n\
                  {\"event\":\"assistant\"}\n"
            ),
            vec![HeadlessEvent::TurnStart]
        );

        let mut claude =
            HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Claude, false);
        assert_eq!(
            claude.feed(
                b"{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sid-1\"}\n\
                  {\"type\":\"assistant\",\"message\":{}}\n\
                  {\"type\":\"result\",\"result\":\"Done\"}\n"
            ),
            vec![
                HeadlessEvent::Init("sid-1".into()),
                HeadlessEvent::TurnStart,
                HeadlessEvent::TurnEnd("Done".into()),
            ]
        );

        let mut known = HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Agy, true);
        assert_eq!(
            known.feed(b"{\"event\":\"init\",\"conversation_id\":\"conv-abc\"}\n"),
            Vec::<HeadlessEvent>::new()
        );
    }

    #[test]
    fn headless_stream_scanner_shrinks_buffer_after_large_line() {
        let mut scan = HeadlessStreamScanner::new(protoagent_core::agent::AgentKind::Claude, true);
        let big = vec![b'a'; 512 << 10];
        assert!(scan.feed(&big).is_empty());
        assert!(scan.buf.capacity() >= 512 << 10);
        assert!(scan.feed(b"\n").is_empty());
        assert!(
            scan.buf.capacity() <= HeadlessStreamScanner::SHRINK_BYTES,
            "buf stayed large: {}",
            scan.buf.capacity()
        );
    }

    #[test]
    fn record_output_with_handles_mid_line_feed_attach_and_reclaim() {
        let home = temp("midline");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Claude,
            ..Session::new("m", "claude", "claude", info, None, &home)
        };
        let mut scan = HeadlessStreamScanner::new(s.kind, false);

        // Start a line while `feed` is None (buffers partial bytes in `scan.buf`).
        let (_, ev1) = s.record_output_with(br#"{"type":"result","#, Some(&mut scan));
        assert!(ev1.is_empty());
        assert!(!scan.buf.is_empty());

        // Attach `feed` mid-line; cold snapshot loads the partial bytes from the log.
        let (_snap, _total, _sub) = s.attach_feed_snapshot();
        // Complete the line while `feed` is Some: single-pass parse emits TurnEnd and resets `scan.buf`.
        let (_, ev2) = s.record_output_with(br#""result":"Finished ok"}"#, Some(&mut scan));
        assert!(ev2.is_empty());
        let (_, ev3) = s.record_output_with(b"\n", Some(&mut scan));
        assert_eq!(ev3, vec![HeadlessEvent::TurnEnd("Finished ok".into())]);
        assert!(scan.buf.is_empty(), "partial buffer cleared on handoff");

        // Reclaim `feed` cleanly (no partial line) and process the next event with `feed` == None.
        assert!(!s.feed.lock().unwrap().as_ref().unwrap().has_partial_line());
        *s.feed.lock().unwrap() = None;
        let (_, ev4) = s.record_output_with(
            br#"{"type":"assistant","message":{}}"#.as_slice(),
            Some(&mut scan),
        );
        assert!(ev4.is_empty());
        let (_, ev5) = s.record_output_with(b"\n", Some(&mut scan));
        assert_eq!(ev5, vec![HeadlessEvent::TurnStart]);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agy_step_update_emits_turn_start_with_and_without_feed() {
        let home = temp("agy-step-update");
        let info = SessionInfo {
            workdir: home.display().to_string(),
            ..Default::default()
        };
        let s = Session {
            headless: true,
            kind: protoagent_core::agent::AgentKind::Agy,
            ..Session::new("a", "agy", "agy", info, None, &home)
        };
        let mut scan = HeadlessStreamScanner::new(s.kind, true);

        let step_line = br#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"tool","tool_name":"read_file"}}"#;
        let result_line =
            br#"{"event":"result","result":{"status":"SUCCESS","response":"All good."}}"#;

        // With `feed == None` (scanner path).
        let (_, evs) =
            s.record_output_with(&[step_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnStart]);
        let (_, evs) =
            s.record_output_with(&[result_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnEnd("All good.".into())]);

        // With `feed == Some` (single-pass feed + scanner path).
        let (_snap, _total, _sub) = s.attach_feed_snapshot();
        let (_, evs) =
            s.record_output_with(&[step_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnStart]);
        let (_, evs) =
            s.record_output_with(&[result_line.as_slice(), b"\n"].concat(), Some(&mut scan));
        assert_eq!(evs, vec![HeadlessEvent::TurnEnd("All good.".into())]);

        let _ = std::fs::remove_dir_all(&home);
    }
}
